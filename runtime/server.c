// ----- Library: web servers --------------------------------------------------
//
// Included at the end of runtime.c (with DESTRIER_SERVER defined) in programs
// that use the `server` module. `app.serve(...)` calls `destrier_server_run`,
// which listens and answers connections with an event loop (see "The event
// loop"): HTTP/1.1 with keep-alive, HTTPS over the bundled Mbed TLS (tls.c),
// static files, streamed answers and websockets. An open connection that
// waits costs no thread: only requests being answered do.
//
// An HTTP request crosses to Destrier as values: the program's `request`
// function reads its parts (`server_request_*`, see "Requests as Destrier
// values") and gives its response with `server_reply`, which the server
// writes out from the response's own map and bytes. Websocket events, jobs
// and schedules cross as text made of fields, each written as its length
// in bytes, `:`, then the text (see library/server.dst), and are answered
// the same way.
//
// A handler's statements run in order on the server thread that took its
// request: the thread pool is left to the script. Handlers are atomic, so their writes
// to files, their prints and their publishes wait for the end of the
// handler; requests that write the same file take turns, in the order they
// arrived (see "Order of writes across requests").

#include <ctype.h>
#include <fcntl.h>
#include <stdarg.h>
#include <strings.h>
#ifndef DESTRIER_WINDOWS
#include <arpa/inet.h>
#include <netdb.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <sys/socket.h>
#endif
#ifdef __GLIBC__
#include <stdio_ext.h>
#endif
#if defined(__linux__)
#include <sys/sendfile.h>
#include <sys/syscall.h>
#elif defined(__APPLE__)
#include <mach/mach.h>
#endif
#if defined(DESTRIER_WINDOWS)
// Windows: wepoll (runtime/wepoll), epoll's calls on Winsock's own poller,
// included first by win32.h. It reports a socket once (EPOLLONESHOT) but
// has no edge-triggered mode.
#define WEB_EPOLL 1
#define EPOLL_CLOEXEC 0
static int web_epoll_create1(int flags) {
    HANDLE poller = epoll_create1(flags);
    return poller == NULL ? -1 : (int)(intptr_t)poller;
}
static int web_epoll_ctl(int poller, int operation, int descriptor, struct epoll_event *event) {
    return epoll_ctl((HANDLE)(intptr_t)poller, operation, (SOCKET)descriptor, event);
}
static int web_epoll_wait(int poller, struct epoll_event *events, int most, int milliseconds) {
    return epoll_wait((HANDLE)(intptr_t)poller, events, most, milliseconds);
}
static void web_epoll_close(int poller) {
    epoll_close((HANDLE)(intptr_t)poller);
}
#elif defined(__linux__) && !defined(DESTRIER_KQUEUE)
#include <sys/epoll.h>
#define WEB_EPOLL 1
#define web_epoll_create1 epoll_create1
#define web_epoll_ctl epoll_ctl
#define web_epoll_wait epoll_wait
#define web_epoll_close close
#elif defined(__APPLE__) || defined(__FreeBSD__) || defined(__OpenBSD__) || defined(__NetBSD__) || \
    defined(DESTRIER_KQUEUE)
// DESTRIER_KQUEUE: kqueue on Linux too, through libkqueue (to test it there).
#include <sys/event.h>
#define WEB_EPOLL 0
#else
#error "the web server needs epoll or kqueue"
#endif

// The pipes that wake the server's threads (to stop, to take a ready
// connection) are watched by the poller: on Windows, which watches only
// sockets, they are pairs of connected sockets.
#ifdef DESTRIER_WINDOWS
#define web_pipe destrier_win_socketpair
#define web_pipe_write(descriptor, bytes, length) send((descriptor), (bytes), (length), 0)
#define web_pipe_read(descriptor, bytes, length) recv((descriptor), (bytes), (length), 0)
#define web_pipe_close socket_close
#else
#define web_pipe pipe
#define web_pipe_write write
#define web_pipe_read read
#define web_pipe_close close
#endif

#ifndef MSG_NOSIGNAL
#define MSG_NOSIGNAL 0
#endif

typedef struct DestrierTls DestrierTls;
typedef struct DestrierTlsServer DestrierTlsServer;
DestrierTlsServer *destrier_tls_server_new(const char *certificate, const char *key, char **error);
void destrier_tls_server_end(DestrierTlsServer *server);
DestrierTls *destrier_tls_accept(DestrierTlsServer *server, int socket);
int destrier_tls_shake(DestrierTls *tls);
int destrier_tls_send(DestrierTls *tls, const unsigned char *bytes, size_t length);
long destrier_tls_receive(DestrierTls *tls, unsigned char *bytes, size_t length);
long destrier_tls_pending(DestrierTls *tls);
void destrier_tls_end(DestrierTls *tls);
void destrier_sha1(const unsigned char *input, size_t length, unsigned char out[20]);
void destrier_base64(const unsigned char *input, size_t length, char *out, size_t room);

#define WEB_HEAD_LIMIT (64 * 1024)
#define WEB_BODY_LIMIT (32 * 1024 * 1024)  // unless `Server(body_limit = ...)` says
#define WEB_MESSAGE_LIMIT (16 * 1024 * 1024)
#define WEB_IDLE_MILLISECONDS 60000
#define WEB_READ_MILLISECONDS 30000
#define WEB_DRAIN_SECONDS 10
// A request must arrive at this rate at least, past WEB_READ_MILLISECONDS: a
// client sending a byte now and then does not keep its connection.
#define WEB_READ_BYTES_PER_SECOND 1000
#define WEB_MULTIPART_PARTS 1000       // a form of more parts gets a 413
#define WEB_QUEUE_LIMIT (16 << 20)     // bytes of topic messages waiting for a websocket
#define WEB_PING_MILLISECONDS 30000  // a quiet websocket is pinged

// What a connection's server thread must look at (WebConnection.wanted).
#define WEB_WANT_READ 1u   // the socket is readable
#define WEB_WANT_TOPIC 2u  // topic messages wait
#define WEB_WANT_TIME 4u   // its deadline passed
#define WEB_WANT_STOP 8u   // the server stops

// ----- Growing text -------------------------------------------------------------

typedef struct WebText {
    char *bytes;
    size_t length;
    size_t capacity;
    bool borrowed;  // `bytes` is a buffer on the caller's stack, not to be freed
} WebText;

static void web_add(WebText *text, const char *bytes, size_t length) {
    if (text->length + length + 1 > text->capacity) {
        size_t capacity = text->capacity == 0 ? 256 : text->capacity;
        while (capacity < text->length + length + 1) {
            capacity *= 2;
        }
        if (text->borrowed) {
            char *grown = allocate_bytes(capacity);
            memcpy(grown, text->bytes, text->length);
            text->bytes = grown;
            text->borrowed = false;
        } else {
            text->bytes = realloc(text->bytes, capacity);
        }
        if (text->bytes == NULL) {
            out_of_memory();
        }
        text->capacity = capacity;
    }
    memcpy(text->bytes + text->length, bytes, length);
    text->length += length;
    text->bytes[text->length] = '\0';
}

static void web_add_c(WebText *text, const char *bytes) {
    web_add(text, bytes, strlen(bytes));
}

// Writes `number` in decimal at the end of `out` (20 bytes of room), and
// gives where it starts.
static char *web_digits(size_t number, char *out_end) {
    char *at = out_end;
    do {
        *--at = (char)('0' + number % 10);
        number /= 10;
    } while (number != 0);
    return at;
}

static void web_add_number(WebText *text, size_t number) {
    char room[24];
    char *start = web_digits(number, room + sizeof room);
    web_add(text, start, (size_t)(room + sizeof room - start));
}

// A field's start: its length in bytes, then `:`.
static void web_add_length(WebText *text, size_t length) {
    char room[24];
    room[23] = ':';
    char *start = web_digits(length, room + 23);
    web_add(text, start, (size_t)(room + sizeof room - start));
}

static void web_add_format(WebText *text, const char *format, ...) {
    char small[512];
    va_list arguments;
    va_start(arguments, format);
    int length = vsnprintf(small, sizeof small, format, arguments);
    va_end(arguments);
    if (length < 0) {
        return;
    }
    if ((size_t)length < sizeof small) {
        web_add(text, small, (size_t)length);
        return;
    }
    char *large = allocate_bytes((size_t)length + 1);
    va_start(arguments, format);
    vsnprintf(large, (size_t)length + 1, format, arguments);
    va_end(arguments);
    web_add(text, large, (size_t)length);
    free(large);
}

static char *web_copy(const char *bytes, size_t length) {
    char *copy = allocate_bytes(length + 1);
    memcpy(copy, bytes, length);
    copy[length] = '\0';
    return copy;
}

// ----- UTF-8 and fields -----------------------------------------------------------

// The length of the well-formed UTF-8 sequence at `bytes`, or 0.
static size_t web_utf8_sequence(const unsigned char *bytes, size_t left) {
    unsigned char first = bytes[0];
    if (first < 0x80) {
        return 1;
    }
    size_t length;
    uint32_t point;
    if (first >= 0xC2 && first <= 0xDF) {
        length = 2;
        point = first & 0x1F;
    } else if (first >= 0xE0 && first <= 0xEF) {
        length = 3;
        point = first & 0x0F;
    } else if (first >= 0xF0 && first <= 0xF4) {
        length = 4;
        point = first & 0x07;
    } else {
        return 0;
    }
    if (left < length) {
        return 0;
    }
    for (size_t index = 1; index < length; index++) {
        if ((bytes[index] & 0xC0) != 0x80) {
            return 0;
        }
        point = (point << 6) | (bytes[index] & 0x3F);
    }
    if ((length == 3 && (point < 0x800 || (point >= 0xD800 && point <= 0xDFFF))) ||
        (length == 4 && (point < 0x10000 || point > 0x10FFFF))) {
        return 0;
    }
    return length;
}

// How many bytes from the start are well-formed UTF-8: `length` for
// well-formed text.
static size_t web_utf8_prefix(const char *bytes, size_t length) {
    const unsigned char *at = (const unsigned char *)bytes;
    size_t index = 0;
    // The usual case, well-formed text, is checked at once.
    while (index < length) {
        index += (size_t)ascii_run(at + index, (int64_t)(length - index));
        if (index == length) {
            break;
        }
        size_t sequence = web_utf8_sequence(at + index, length - index);
        if (sequence == 0) {
            break;
        }
        index += sequence;
    }
    return index;
}

// The text with each byte that is not part of well-formed UTF-8 replaced
// by U+FFFD, into `clean`; `index` bytes from the start are well-formed.
static void web_clean(WebText *clean, const char *bytes, size_t length, size_t index) {
    const unsigned char *at = (const unsigned char *)bytes;
    web_add(clean, bytes, index);
    while (index < length) {
        size_t start = index;
        while (index < length) {
            size_t sequence = at[index] < 0x80 ? 1 : web_utf8_sequence(at + index, length - index);
            if (sequence == 0) {
                break;
            }
            index += sequence;
        }
        web_add(clean, bytes + start, index - start);
        if (index < length) {
            web_add(clean, "\xEF\xBF\xBD", 3);
            index++;
        }
    }
}

// A Destrier string of the text, cleaned as `web_field` cleans it.
static String *web_string_clean(const char *bytes, size_t length) {
    size_t index = web_utf8_prefix(bytes, length);
    if (index == length) {
        return length == 1 ? (String *)&ascii_strings[(unsigned char)bytes[0]]
                           : destrier_string_new(bytes, (int64_t)length);
    }
    WebText clean = {0};
    web_clean(&clean, bytes, length, index);
    String *string = destrier_string_new(clean.bytes, (int64_t)clean.length);
    free(clean.bytes);
    return string;
}

// Adds text as a field: its length in bytes, `:`, then the text, with each
// byte that is not part of well-formed UTF-8 replaced by U+FFFD. Runs of
// well-formed text are copied whole.
static void web_field(WebText *text, const char *bytes, size_t length) {
    size_t index = web_utf8_prefix(bytes, length);
    if (index == length) {
        web_add_length(text, length);
        web_add(text, bytes, length);
        return;
    }
    WebText clean = {0};
    web_clean(&clean, bytes, length, index);
    web_add_length(text, clean.length);
    if (clean.length > 0) {
        web_add(text, clean.bytes, clean.length);
    }
    free(clean.bytes);
}

// Adds bytes as a field as they are: a request's body.
static void web_field_bytes(WebText *text, const char *bytes, size_t length) {
    web_add_length(text, length);
    web_add(text, bytes, length);
}

static void web_field_c(WebText *text, const char *bytes) {
    web_field(text, bytes, strlen(bytes));
}

// Reads the field at `*at` (before `end`): sets its bytes and length and
// moves past it. False when the text is not a field.
static bool web_read_field(const char **at, const char *end, const char **bytes,
                           size_t *length) {
    const char *cursor = *at;
    size_t size = 0;
    if (cursor >= end || !isdigit((unsigned char)*cursor)) {
        return false;
    }
    while (cursor < end && isdigit((unsigned char)*cursor)) {
        size = size * 10 + (size_t)(*cursor - '0');
        cursor++;
    }
    if (cursor >= end || *cursor != ':') {
        return false;
    }
    cursor++;
    const char *start = cursor;
    if ((size_t)(end - cursor) < size) {
        return false;
    }
    cursor += size;
    *bytes = start;
    *length = (size_t)(cursor - start);
    *at = cursor;
    return true;
}

// `server_fields(text)`: the fields of a text made of fields, as a list of
// strings (library/server.dst reads requests with it). Stops at the first
// part that is not a field.
List *destrier_server_fields(String *text, const TypeInfo *info) {
    Pieces pieces = {0};
    const char *at = text->bytes;
    const char *end = text->bytes + text->length;
    const char *item;
    size_t item_length;
    while (web_read_field(&at, end, &item, &item_length)) {
        pieces_add(&pieces, info, item, (int64_t)item_length);
    }
    return pieces_finish(&pieces, info);
}

// The fields of a text, as copies.
typedef struct WebFields {
    char **items;
    size_t *lengths;
    size_t count;
} WebFields;

static WebFields web_fields(const char *bytes, size_t length) {
    WebFields fields = {0};
    const char *at = bytes;
    const char *end = bytes + length;
    const char *item;
    size_t item_length;
    while (web_read_field(&at, end, &item, &item_length)) {
        fields.items = realloc(fields.items, (fields.count + 1) * sizeof(char *));
        fields.lengths = realloc(fields.lengths, (fields.count + 1) * sizeof(size_t));
        if (fields.items == NULL || fields.lengths == NULL) {
            out_of_memory();
        }
        fields.items[fields.count] = web_copy(item, item_length);
        fields.lengths[fields.count] = item_length;
        fields.count++;
    }
    return fields;
}

static void web_fields_free(WebFields *fields) {
    for (size_t index = 0; index < fields->count; index++) {
        free(fields->items[index]);
    }
    free(fields->items);
    free(fields->lengths);
    *fields = (WebFields){0};
}

static const char *web_field_at(WebFields *fields, size_t index) {
    return index < fields->count ? fields->items[index] : "";
}

// ----- The server's state ------------------------------------------------------------

// One server runs at a time.
static pthread_mutex_t web_running_lock = PTHREAD_MUTEX_INITIALIZER;
static bool web_running = false;

static Closure *web_answer;
static Adapter1 web_adapter;
// What answers HTTP requests, given each one's `WebCall`.
static Closure *web_request_answer;
static Adapter1 web_request_adapter;
static DestrierTlsServer *web_tls;
static int web_stop[2] = {-1, -1};
static WebFields web_mounts;   // alternating: path, folder
// Whether the app has middleware: its files then go through it.
static bool web_layered = false;
static WebFields web_caches;   // alternating: path, `cache-control`
static WebFields web_sockets;  // websocket paths, by index
static size_t web_body_limit = WEB_BODY_LIMIT;

// Connections still open, so that stopping waits for them.
static pthread_mutex_t web_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t web_changed = PTHREAD_COND_INITIALIZER;
static int64_t web_active = 0;   // open connections
static int64_t web_workers = 0;  // server threads, under `web_lock`
// The server was asked to stop: no new requests start.
static _Atomic bool web_closing = false;
// The server threads end.
static _Atomic bool web_leaving = false;
static _Atomic int64_t web_next_connection = 1;

typedef struct WebMessage {
    char *topic;
    char *text;
    struct WebMessage *next;
} WebMessage;

// A file found for the middleware: what it answers with, kept until the
// middleware has seen its head (see web_state_file).
typedef struct WebFound {
    int status;
    WebText head;  // as HTTP writes it
    // Its body: an open file, or bytes of the program, or bytes of its own.
    int descriptor;  // -1 for none
    const char *bytes;
    char *owned;
    long long length;
} WebFound;

typedef struct WebConnection {
    int socket;
    DestrierTls *tls;
    int64_t id;
    char address[64];
    bool counted;  // among its address's (web_client_count)
    // The client of the request being answered and whether it came over
    // HTTPS, as the trusted proxies before the server say (web_behind).
    char client[64];
    bool secure;
    // Received bytes, from `start` to `end`, not used yet.
    char *buffer;
    size_t start;
    size_t end;
    size_t capacity;
    bool failed;
    // The request being answered.
    bool http10;
    bool head_only;
    bool stream_started;
    // Set while a file is looked up for the middleware: what would be sent
    // goes there.
    WebFound *holding;
    // The files of the request's uploads, deleted once it is answered.
    char **uploads;
    size_t upload_count;
    // Websocket: which socket of the app, its handler's state, the message
    // being received (in pieces) and the topic messages waiting.
    bool websocket;
    size_t socket_index;
    char *socket_state;
    WebText socket_message;
    bool in_message;
    WebMessage *messages;
    WebMessage *last_message;
    size_t message_bytes;
    bool flooded;  // more waited than WEB_QUEUE_LIMIT: it closes
    struct WebMember *topics;  // the topics it joined, under `web_topics_lock`
    // The event loop (see there). `lock` guards the fields below it, and
    // `messages`.
    bool incomplete;  // the bytes buffered end inside a request or frame
    bool parsing;     // reading from the buffer only
    bool continued;   // "100 Continue" was sent for the request buffered
    // The request that is arriving: when its first bytes came (0 for none),
    // where the search for the end of its head goes on, how many bytes it
    // has in all once its head told, and its chunked body read so far (up
    // to `chunks_read`), all counted from `start`.
    int64_t arriving_since;
    size_t head_searched;
    size_t request_length;
    size_t chunks_read;
    WebText chunks;
    bool ended;       // the client closed its side
    bool handshaken;  // TLS
    bool unread;      // `web_take` stopped with the buffer full: bytes may wait in the socket
    bool pinged;      // the websocket's last ping has had no answer
    int64_t deadline; // when a quiet connection is closed (or pinged)
    pthread_mutex_t lock;
    uint32_t slot;
    uint32_t generation;
    bool in_use;
    bool busy;      // a server thread has it, or it waits in the ready queue
    bool armed;     // the poller will report it readable
    unsigned wanted;  // WEB_WANT_*: what the thread that has it must look at
} WebConnection;

// Whether pages are rendered with the request's cookies
// (`Server(personal_pages = true)`).
static bool web_personal_pages = false;

// How many proxies before the server are trusted to say who the client is
// (`Server(trusted_proxies = ...)`).
static int web_proxies = 0;

// The connection whose request this thread answers.
static _Thread_local WebConnection *web_current = NULL;

static void web_stop_signal(int signal) {
    (void)signal;
    if (web_stop[1] >= 0) {
        char byte = 1;
        ssize_t written = web_pipe_write(web_stop[1], &byte, 1);
        (void)written;
    }
}

#ifdef DESTRIER_WINDOWS
static BOOL WINAPI web_stop_console(DWORD event) {
    (void)event;
    web_stop_signal(0);
    return TRUE;
}

// Windows sends no SIGTERM: another program asks the server to stop as
// Ctrl-C would by setting the event `Local\destrier-stop-<process id>`
// (how the tests stop it; a service manager can too).
static DWORD WINAPI web_stop_event_wait(LPVOID event) {
    WaitForSingleObject((HANDLE)event, INFINITE);
    web_stop_signal(0);
    return 0;
}

static void web_stop_event_start(void) {
    static bool started = false;
    if (started) {
        return;
    }
    started = true;
    char name[64];
    snprintf(name, sizeof name, "Local\\destrier-stop-%lu", (unsigned long)GetCurrentProcessId());
    HANDLE event = CreateEventA(NULL, TRUE, FALSE, name);
    if (event != NULL) {
        HANDLE thread = CreateThread(NULL, 0, web_stop_event_wait, event, 0, NULL);
        if (thread != NULL) {
            CloseHandle(thread);
        }
    }
}
#endif

static bool web_stopping(void) {
    return atomic_load(&web_closing);
}

static void web_close_on_exec(int descriptor) {
#ifdef DESTRIER_WINDOWS
    // Sockets: handles a started program must not inherit.
    SetHandleInformation((HANDLE)(intptr_t)descriptor, HANDLE_FLAG_INHERIT, 0);
#else
    fcntl(descriptor, F_SETFD, FD_CLOEXEC);
#endif
}

// ----- Order of writes across requests --------------------------------------------
//
// Each request gets a turn when it arrives. Inside its handler's atomic
// group, the first write to a file claims the file until the group ends.
// A claim held by a request that arrived earlier is waited for; one held by
// a request that arrived later is taken back: that request gives way, its
// group is undone and runs again. So two requests that write the same file
// do it one after the other, in the order they arrived, and an append is
// never lost. A wait that lasts too long (a wait the other way, on a
// database) also gives way.

#define WEB_CLAIM_PATIENCE 2000000000LL  // nanoseconds

typedef struct WebTurn {
    int64_t number;
    char **targets;  // the files it claimed
    size_t count;
    // An earlier request needs one of its files: it must give way.
    bool wounded;
    // In `web_turns`: only once it claimed a file (a request that claims
    // none holds nothing up, and nobody needs to see it).
    bool listed;
    struct WebTurn *next;
} WebTurn;

static pthread_mutex_t web_turn_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t web_turn_changed = PTHREAD_COND_INITIALIZER;
static WebTurn *web_turns = NULL;
static WebTurn *web_last_turn = NULL;
static _Atomic int64_t web_turn_counter = 0;
static _Thread_local WebTurn *web_turn = NULL;

static void web_turn_begin(void) {
    WebTurn *turn = allocate_bytes(sizeof(WebTurn));
    memset(turn, 0, sizeof(WebTurn));
    turn->number = atomic_fetch_add(&web_turn_counter, 1) + 1;
    web_turn = turn;
}

static void web_clear_targets(WebTurn *turn) {
    for (size_t index = 0; index < turn->count; index++) {
        free(turn->targets[index]);
    }
    free(turn->targets);
    turn->targets = NULL;
    turn->count = 0;
    turn->wounded = false;
}

static void web_turn_end(void) {
    WebTurn *turn = web_turn;
    if (turn == NULL) {
        return;
    }
    web_turn = NULL;
    if (!turn->listed) {
        free(turn);
        return;
    }
    pthread_mutex_lock(&web_turn_lock);
    WebTurn *previous = NULL;
    for (WebTurn *other = web_turns; other != NULL; other = other->next) {
        if (other == turn) {
            if (previous == NULL) {
                web_turns = turn->next;
            } else {
                previous->next = turn->next;
            }
            if (web_last_turn == turn) {
                web_last_turn = previous;
            }
            break;
        }
        previous = other;
    }
    web_clear_targets(turn);
    pthread_cond_broadcast(&web_turn_changed);
    pthread_mutex_unlock(&web_turn_lock);
    free(turn);
}

static bool web_holds(WebTurn *turn, const char *target) {
    for (size_t index = 0; index < turn->count; index++) {
        if (strcmp(turn->targets[index], target) == 0) {
            return true;
        }
    }
    return false;
}

// Claims a file for the thread's request, waiting for an earlier request
// that holds it. False when the request must give way (its group then runs
// again).
static bool server_claim(const char *normalized) {
    WebTurn *turn = web_turn;
    if (turn == NULL) {
        return true;
    }
    int64_t started = now();
    pthread_mutex_lock(&web_turn_lock);
    for (;;) {
        if (web_holds(turn, normalized)) {
            pthread_mutex_unlock(&web_turn_lock);
            return true;
        }
        if (turn->wounded) {
            break;
        }
        WebTurn *holder = NULL;
        for (WebTurn *other = web_turns; other != NULL && holder == NULL; other = other->next) {
            if (other != turn && web_holds(other, normalized)) {
                holder = other;
            }
        }
        if (holder == NULL) {
            if (!turn->listed) {
                turn->listed = true;
                if (web_last_turn == NULL) {
                    web_turns = turn;
                } else {
                    web_last_turn->next = turn;
                }
                web_last_turn = turn;
            }
            turn->targets = realloc(turn->targets, (turn->count + 1) * sizeof(char *));
            if (turn->targets == NULL) {
                out_of_memory();
            }
            turn->targets[turn->count++] = copy_text(normalized);
            pthread_mutex_unlock(&web_turn_lock);
            return true;
        }
        if (holder->number > turn->number && !holder->wounded) {
            holder->wounded = true;
            pthread_cond_broadcast(&web_turn_changed);
        }
        if (now() - started > WEB_CLAIM_PATIENCE) {
            break;
        }
        struct timespec limit;
        clock_gettime(CLOCK_REALTIME, &limit);
        limit.tv_nsec += 50000000;
        if (limit.tv_nsec >= 1000000000) {
            limit.tv_sec++;
            limit.tv_nsec -= 1000000000;
        }
        pthread_cond_timedwait(&web_turn_changed, &web_turn_lock, &limit);
    }
    pthread_mutex_unlock(&web_turn_lock);
    atomic_conflict = true;
    return false;
}

// Whether the thread's request must give way before it commits.
static bool server_must_retry(void) {
    WebTurn *turn = web_turn;
    if (turn == NULL || !turn->listed) {
        return false;
    }
    pthread_mutex_lock(&web_turn_lock);
    bool wounded = turn->wounded;
    pthread_mutex_unlock(&web_turn_lock);
    return wounded;
}

// Once the thread's outermost group is done: its files are free.
static void server_turn_done(void) {
    WebTurn *turn = web_turn;
    if (turn == NULL || !turn->listed) {
        return;
    }
    pthread_mutex_lock(&web_turn_lock);
    web_clear_targets(turn);
    pthread_cond_broadcast(&web_turn_changed);
    pthread_mutex_unlock(&web_turn_lock);
}

// ----- Topics -------------------------------------------------------------------------

// A connection's membership of a topic: in the topic's list and in the
// connection's.
typedef struct WebMember {
    struct WebTopic *topic;
    WebConnection *connection;
    struct WebMember *next;  // of the topic
    struct WebMember *previous;
    struct WebMember *next_topic;  // of the connection
} WebMember;

// A topic that has members, in the chain of its bucket.
typedef struct WebTopic {
    char *name;
    uint64_t hash;
    WebMember *members;
    struct WebTopic *next;
} WebTopic;

static pthread_mutex_t web_topics_lock = PTHREAD_MUTEX_INITIALIZER;
static WebTopic **web_topics = NULL;  // grown to keep the chains short
static size_t web_topic_buckets = 0;
static size_t web_topic_count = 0;

static uint64_t web_text_hash(const char *text) {
    uint64_t hash = 1469598103934665603ULL;
    for (const unsigned char *at = (const unsigned char *)text; *at != '\0'; at++) {
        hash = (hash ^ *at) * 1099511628211ULL;
    }
    return hash;
}

// The link to the topic of this name, or to the end of its chain. Called
// with the lock held and buckets made.
static WebTopic **web_topic_link(const char *name, uint64_t hash) {
    WebTopic **link = &web_topics[hash % web_topic_buckets];
    while (*link != NULL && ((*link)->hash != hash || strcmp((*link)->name, name) != 0)) {
        link = &(*link)->next;
    }
    return link;
}

static void web_topics_grow(void) {
    size_t count = web_topic_buckets == 0 ? 64 : web_topic_buckets * 2;
    WebTopic **buckets = calloc(count, sizeof(WebTopic *));
    if (buckets == NULL) {
        out_of_memory();
    }
    for (size_t index = 0; index < web_topic_buckets; index++) {
        for (WebTopic *topic = web_topics[index]; topic != NULL;) {
            WebTopic *next = topic->next;
            topic->next = buckets[topic->hash % count];
            buckets[topic->hash % count] = topic;
            topic = next;
        }
    }
    free(web_topics);
    web_topics = buckets;
    web_topic_buckets = count;
}

static void web_join(WebConnection *connection, const char *name) {
    pthread_mutex_lock(&web_topics_lock);
    for (WebMember *member = connection->topics; member != NULL; member = member->next_topic) {
        if (strcmp(member->topic->name, name) == 0) {
            pthread_mutex_unlock(&web_topics_lock);
            return;
        }
    }
    if (web_topic_count >= web_topic_buckets) {
        web_topics_grow();
    }
    uint64_t hash = web_text_hash(name);
    WebTopic **link = web_topic_link(name, hash);
    WebTopic *topic = *link;
    if (topic == NULL) {
        topic = allocate_bytes(sizeof(WebTopic));
        *topic = (WebTopic){copy_text(name), hash, NULL, NULL};
        *link = topic;
        web_topic_count++;
    }
    WebMember *member = allocate_bytes(sizeof(WebMember));
    *member = (WebMember){topic, connection, topic->members, NULL, connection->topics};
    if (topic->members != NULL) {
        topic->members->previous = member;
    }
    topic->members = member;
    connection->topics = member;
    pthread_mutex_unlock(&web_topics_lock);
}

// Leaves `name`, or every topic when it is NULL.
static void web_leave(WebConnection *connection, const char *name) {
    pthread_mutex_lock(&web_topics_lock);
    WebMember **link = &connection->topics;
    while (*link != NULL) {
        WebMember *member = *link;
        WebTopic *topic = member->topic;
        if (name != NULL && strcmp(topic->name, name) != 0) {
            link = &member->next_topic;
            continue;
        }
        *link = member->next_topic;
        if (member->previous != NULL) {
            member->previous->next = member->next;
        } else {
            topic->members = member->next;
        }
        if (member->next != NULL) {
            member->next->previous = member->previous;
        }
        free(member);
        if (topic->members == NULL) {
            *web_topic_link(topic->name, topic->hash) = topic->next;
            web_topic_count--;
            free(topic->name);
            free(topic);
        }
    }
    pthread_mutex_unlock(&web_topics_lock);
}

static void web_want(WebConnection *connection, unsigned wanted);

static void web_deliver(const char *name, const char *text) {
    size_t size = strlen(name) + strlen(text) + sizeof(WebMessage);
    pthread_mutex_lock(&web_topics_lock);
    WebTopic *topic =
        web_topic_buckets == 0 ? NULL : *web_topic_link(name, web_text_hash(name));
    for (WebMember *member = topic == NULL ? NULL : topic->members; member != NULL;
         member = member->next) {
        WebConnection *connection = member->connection;
        pthread_mutex_lock(&connection->lock);
        if (connection->flooded || connection->message_bytes + size > WEB_QUEUE_LIMIT) {
            // It reads too slowly for what its topics say: it is closed
            // rather than left to fill the memory.
            connection->flooded = true;
        } else {
            WebMessage *message = allocate_bytes(sizeof(WebMessage));
            message->topic = copy_text(name);
            message->text = copy_text(text);
            message->next = NULL;
            if (connection->last_message == NULL) {
                connection->messages = message;
            } else {
                connection->last_message->next = message;
            }
            connection->last_message = message;
            connection->message_bytes += size;
        }
        pthread_mutex_unlock(&connection->lock);
        web_want(connection, WEB_WANT_TOPIC);
    }
    pthread_mutex_unlock(&web_topics_lock);
}

static void web_jobs_group_done(Group *group, Group *parent, bool committed);

// Publishes made inside an atomic group wait for it to commit.
typedef struct WebHeld {
    Group *group;
    char *topic;
    char *text;
    struct WebHeld *next;
} WebHeld;

static _Thread_local WebHeld *web_held = NULL;

void destrier_server_publish(String *topic, String *text) {
    if (current_group == NULL) {
        web_deliver(topic->bytes, text->bytes);
        return;
    }
    WebHeld *held = allocate_bytes(sizeof(WebHeld));
    held->group = current_group;
    held->topic = copy_text(topic->bytes);
    held->text = copy_text(text->bytes);
    held->next = NULL;
    WebHeld **slot = &web_held;
    while (*slot != NULL) {
        slot = &(*slot)->next;
    }
    *slot = held;
}

// An atomic group ended: its publishes go to its parent, out (when it was
// the outermost and committed), or away (when it was undone).
static void server_group_done(Group *group, Group *parent, bool committed) {
    web_jobs_group_done(group, parent, committed);
    WebHeld **slot = &web_held;
    while (*slot != NULL) {
        WebHeld *held = *slot;
        if (held->group != group) {
            slot = &held->next;
            continue;
        }
        if (committed && parent != NULL) {
            held->group = parent;
            slot = &held->next;
            continue;
        }
        *slot = held->next;
        if (committed) {
            web_deliver(held->topic, held->text);
        }
        free(held->topic);
        free(held->text);
        free(held);
    }
}

// ----- Connections ----------------------------------------------------------------------

static bool web_send(WebConnection *connection, const char *bytes, size_t length) {
    if (connection->failed) {
        return false;
    }
    if (connection->tls != NULL) {
        if (destrier_tls_send(connection->tls, (const unsigned char *)bytes, length) != 0) {
            connection->failed = true;
        }
        return !connection->failed;
    }
    while (length > 0) {
        ssize_t sent = send(connection->socket, bytes, length, MSG_NOSIGNAL);
        if (sent < 0) {
            if (errno == EINTR) {
                continue;
            }
            connection->failed = true;
            return false;
        }
        bytes += sent;
        length -= (size_t)sent;
    }
    return true;
}

static bool web_send_text(WebConnection *connection, WebText *text) {
    if (connection->holding != NULL) {
        web_add(&connection->holding->head, text->bytes, text->length);
        return true;
    }
    return web_send(connection, text->bytes, text->length);
}

// The most a connection's buffer holds: enough for the largest request
// allowed. What is beyond waits in the socket until the buffer is read.
static size_t web_buffer_most(void) {
    size_t most = web_body_limit + WEB_HEAD_LIMIT + 65536;
    if (most < WEB_MESSAGE_LIMIT + 65536) {
        most = WEB_MESSAGE_LIMIT + 65536;
    }
    return most;
}

// Takes the bytes that have arrived into the buffer, without waiting for
// more. Sets `ended` when the client closed its side, `failed` when the
// connection broke. True when bytes came.
static bool web_take(WebConnection *connection) {
    if (connection->failed || connection->ended) {
        return false;
    }
    if (connection->start > 0) {
        memmove(connection->buffer, connection->buffer + connection->start,
                connection->end - connection->start);
        connection->end -= connection->start;
        connection->start = 0;
    }
    bool took = false;
    size_t most = web_buffer_most();
    connection->unread = false;
    for (;;) {
        if (connection->end >= most) {
            connection->unread = true;
            break;
        }
        if (connection->capacity - connection->end < 16384) {
            connection->capacity = connection->capacity == 0 ? 32768 : connection->capacity * 2;
            connection->buffer = realloc(connection->buffer, connection->capacity);
            if (connection->buffer == NULL) {
                out_of_memory();
            }
        }
        size_t room = connection->capacity - connection->end;
        long received;
        if (connection->tls != NULL) {
            received = destrier_tls_receive(connection->tls,
                                          (unsigned char *)connection->buffer + connection->end,
                                          room);
            if (received == -2) {
                break;  // the rest of a record has not come
            }
        } else {
            do {
                received = (long)recv(connection->socket, connection->buffer + connection->end,
                                      room, MSG_DONTWAIT);
            } while (received < 0 && errno == EINTR);
            if (received < 0 && (errno == EAGAIN || errno == EWOULDBLOCK)) {
                break;
            }
        }
        if (received == 0) {
            connection->ended = true;
            break;
        }
        if (received < 0) {
            connection->failed = true;
            break;
        }
        connection->end += (size_t)received;
        took = true;
        if (connection->tls == NULL && (size_t)received < room) {
            break;  // what had come is all read: asking again would only say so
        }
    }
    return took;
}

// The requests and frames are read from the buffer only: when it ends too
// soon, `incomplete` is set and the reader gives up, to start again once
// more bytes came (see `web_read_request`).
static bool web_fill(WebConnection *connection) {
    connection->incomplete = true;
    return false;
}

static size_t web_buffered(WebConnection *connection) {
    return connection->end - connection->start;
}

// Whether `length` bytes are buffered.
static bool web_need(WebConnection *connection, size_t length) {
    if (web_buffered(connection) >= length) {
        return true;
    }
    return web_fill(connection);
}

// ----- Requests -------------------------------------------------------------------------

typedef struct WebRequest {
    char *method;
    char *path;   // percent-decoded
    char *query;  // as sent
    char *version;
    char **names;  // lowercase
    char **values;
    size_t header_count;
    char *body;
    size_t body_length;
    // The body is in the connection's buffer (not its own copy): it stays
    // there until the request is answered.
    bool body_borrowed;
    bool keep_alive;
} WebRequest;

static void web_request_free(WebRequest *request) {
    free(request->method);
    free(request->path);
    free(request->query);
    free(request->version);
    for (size_t index = 0; index < request->header_count; index++) {
        free(request->names[index]);
        free(request->values[index]);
    }
    free(request->names);
    free(request->values);
    if (!request->body_borrowed) {
        free(request->body);
    }
    *request = (WebRequest){0};
}

static const char *web_header(WebRequest *request, const char *name) {
    for (size_t index = 0; index < request->header_count; index++) {
        if (strcmp(request->names[index], name) == 0) {
            return request->values[index];
        }
    }
    return NULL;
}

static int web_header_count(WebRequest *request, const char *name) {
    int count = 0;
    for (size_t index = 0; index < request->header_count; index++) {
        count += strcmp(request->names[index], name) == 0;
    }
    return count;
}

// Item `from_last` (1 for the last) of a comma-separated list, or the first
// one of a shorter list, without the spaces around it.
static size_t web_list_item(const char *list, int from_last, const char **item) {
    const char *end = list + strlen(list);
    const char *start = end;
    for (int number = 1;; number++) {
        start = end;
        while (start > list && start[-1] != ',') {
            start--;
        }
        if (number >= from_last || start == list) {
            break;
        }
        end = start - 1;
    }
    while (start < end && (*start == ' ' || *start == '\t')) {
        start++;
    }
    while (end > start && (end[-1] == ' ' || end[-1] == '\t')) {
        end--;
    }
    *item = start;
    return (size_t)(end - start);
}

// The client and the scheme that `proxies` trusted proxies tell with
// `x-forwarded-for` and `x-forwarded-proto` (NULL when missing). Each adds
// the address it was called from at the end, so the client is the one the
// farthest trusted proxy added: what stands before it, anyone can write.
// `client` stays as it is when the headers give no address.
static void web_behind(const char *addresses, const char *schemes, int proxies, char client[64],
                       bool *secure) {
    const char *item;
    if (addresses != NULL) {
        size_t length = web_list_item(addresses, proxies, &item);
        char address[64];
        if (length > 0 && length < sizeof address) {
            memcpy(address, item, length);
            address[length] = '\0';
            // "[2001:db8::1]:443" and "203.0.113.1:443" have a port.
            char *start = address;
            char *colon = strchr(address, ':');
            if (address[0] == '[' && strchr(address, ']') != NULL) {
                start = address + 1;
                *strchr(address, ']') = '\0';
            } else if (colon != NULL && strchr(colon + 1, ':') == NULL) {
                *colon = '\0';
            }
            unsigned char number[16];
            if (inet_pton(AF_INET, start, number) == 1 || inet_pton(AF_INET6, start, number) == 1) {
                snprintf(client, 64, "%s", start);
            }
        }
    }
    if (schemes != NULL) {
        size_t length = web_list_item(schemes, proxies, &item);
        if (length > 0) {
            *secure = (length == 5 && strncasecmp(item, "https", 5) == 0) ||
                      (length == 3 && strncasecmp(item, "wss", 3) == 0);
        }
    }
}

// The values of a header, those of one sent several times joined by commas:
// NULL when there is none, else to free.
static char *web_header_joined(WebRequest *request, const char *name) {
    WebText joined = {0};
    for (size_t index = 0; index < request->header_count; index++) {
        if (strcmp(request->names[index], name) == 0) {
            if (joined.bytes != NULL) {
                web_add(&joined, ",", 1);
            }
            web_add(&joined, request->values[index], strlen(request->values[index]));
        }
    }
    if (joined.bytes != NULL) {
        web_add(&joined, "", 1);
    }
    return joined.bytes;
}

// Sets the client and the scheme of the request being answered.
static void web_known_client(WebConnection *connection, WebRequest *request) {
    memcpy(connection->client, connection->address, sizeof connection->client);
    connection->secure = web_tls != NULL;
    if (web_proxies > 0) {
        char *addresses = web_header_joined(request, "x-forwarded-for");
        char *schemes = web_header_joined(request, "x-forwarded-proto");
        web_behind(addresses, schemes, web_proxies, connection->client, &connection->secure);
        free(addresses);
        free(schemes);
    }
}

// Whether a comma-separated header value holds `token` (any case).
static bool web_has_token(const char *value, const char *token) {
    if (value == NULL) {
        return false;
    }
    size_t length = strlen(token);
    const char *at = value;
    while (*at != '\0') {
        while (*at == ' ' || *at == '\t' || *at == ',') {
            at++;
        }
        const char *end = at;
        while (*end != '\0' && *end != ',') {
            end++;
        }
        const char *last = end;
        while (last > at && (last[-1] == ' ' || last[-1] == '\t')) {
            last--;
        }
        if ((size_t)(last - at) == length && strncasecmp(at, token, length) == 0) {
            return true;
        }
        at = end;
    }
    return false;
}

static int web_hex(char digit) {
    if (digit >= '0' && digit <= '9') {
        return digit - '0';
    }
    if (digit >= 'a' && digit <= 'f') {
        return digit - 'a' + 10;
    }
    if (digit >= 'A' && digit <= 'F') {
        return digit - 'A' + 10;
    }
    return -1;
}

// Percent-decodes (and, in a query, turns `+` into a space).
static char *web_decode(const char *bytes, size_t length, bool query, size_t *decoded_length) {
    char *out = allocate_bytes(length + 1);
    size_t written = 0;
    for (size_t index = 0; index < length; index++) {
        char byte = bytes[index];
        if (byte == '%' && index + 2 < length && web_hex(bytes[index + 1]) >= 0 &&
            web_hex(bytes[index + 2]) >= 0) {
            out[written++] = (char)(web_hex(bytes[index + 1]) * 16 + web_hex(bytes[index + 2]));
            index += 2;
        } else if (query && byte == '+') {
            out[written++] = ' ';
        } else {
            out[written++] = byte;
        }
    }
    out[written] = '\0';
    *decoded_length = written;
    return out;
}

// Answers a request the server refuses before Destrier sees it.
static void web_refuse(WebConnection *connection, int status, const char *reason) {
    WebText text = {0};
    char body[256];
    int body_length = snprintf(body, sizeof body, "{\"detail\":\"%s\"}", reason);
    web_add_format(&text,
                   "HTTP/1.1 %d %s\r\ncontent-type: application/json\r\ncontent-length: %d\r\n"
                   "connection: close\r\n\r\n%s",
                   status, reason, body_length, body);
    web_send_text(connection, &text);
    free(text.bytes);
}

// Reads what has come of a chunked body, from where the last call stopped:
// the chunks that are whole go to `connection->chunks`, so a body that
// comes in many pieces is read once. True once the body is whole.
static bool web_read_chunks(WebConnection *connection, size_t request_start, int *status) {
    WebText *body = &connection->chunks;
    for (;;) {
        connection->chunks_read = connection->start - request_start;
        char *line = connection->buffer + connection->start;
        char *line_end = memmem(line, web_buffered(connection), "\r\n", 2);
        if (line_end == NULL) {
            if (web_buffered(connection) > 1024) {
                *status = 400;
            } else {
                web_fill(connection);
            }
            return false;
        }
        size_t size = 0;
        char *at = line;
        for (; at < line_end && web_hex(*at) >= 0; at++) {
            size = size * 16 + (size_t)web_hex(*at);
            if (size > web_body_limit) {
                *status = 413;
                return false;
            }
        }
        // After the size, only an extension (`;name=value`).
        char *after = at;
        while (after < line_end && (*after == ' ' || *after == '\t')) {
            after++;
        }
        if (at == line || (after < line_end && *after != ';') ||
            memchr(line, '\n', (size_t)(line_end - line)) != NULL) {
            *status = 400;
            return false;
        }
        size_t head = (size_t)(line_end - line) + 2;
        if (size == 0) {
            // Trailers, up to the empty line.
            size_t trailers = 0;
            for (;;) {
                char *from = connection->buffer + connection->start + head;
                char *end = memmem(from, web_buffered(connection) - head, "\r\n", 2);
                if (end == NULL) {
                    if (web_buffered(connection) > WEB_HEAD_LIMIT) {
                        *status = 400;
                    } else {
                        web_fill(connection);
                    }
                    return false;
                }
                head += (size_t)(end - from) + 2;
                trailers += (size_t)(end - from);
                if (trailers > WEB_HEAD_LIMIT) {
                    *status = 400;
                    return false;
                }
                if (end == from) {
                    connection->start += head;
                    return true;
                }
            }
        }
        if (body->length + size > web_body_limit) {
            *status = 413;
            return false;
        }
        if (!web_need(connection, head + size + 2)) {
            return false;
        }
        if (memcmp(line + head + size, "\r\n", 2) != 0) {
            *status = 400;
            return false;
        }
        web_add(body, line + head, size);
        connection->start += head + size + 2;
    }
}

// Whether the bytes are a token, as HTTP names methods and headers: letters,
// digits and some signs, no spaces.
static bool web_is_token(const char *bytes, size_t length) {
    for (size_t index = 0; index < length; index++) {
        unsigned char byte = (unsigned char)bytes[index];
        bool word = (byte >= 'a' && byte <= 'z') || (byte >= 'A' && byte <= 'Z') ||
                    (byte >= '0' && byte <= '9');
        if (!word && (byte == '\0' || strchr("!#$%&'*+-.^_`|~", byte) == NULL)) {
            return false;
        }
    }
    return length > 0;
}

// Whether a header's value or a request's target holds no control characters
// (a tab may stand in a value).
static bool web_is_plain(const char *bytes, size_t length, bool tabs) {
    for (size_t index = 0; index < length; index++) {
        unsigned char byte = (unsigned char)bytes[index];
        if ((byte < 0x20 && !(tabs && byte == '\t')) || byte == 0x7F) {
            return false;
        }
    }
    return true;
}

// Reads the next request from the buffer. Returns 1, 0 when the buffer
// does not hold all of it yet, or an HTTP status to refuse it with.
//
// What two programs could read differently (a proxy before the server, and
// the server) is refused, never guessed at: a request hidden in another's
// body would otherwise pass the proxy unseen. So: one `content-length` or
// one `transfer-encoding: chunked`, never both, no space before a colon, no
// bare line breaks.
static int web_parse_request(WebConnection *connection, WebRequest *request) {
    char *head_end;
    if (connection->request_length > web_buffered(connection)) {
        // The head said how long it is: nothing to read again until then.
        web_fill(connection);
        return 0;
    }
    for (;;) {
        // Empty lines before a request are allowed.
        while (web_buffered(connection) >= 2 &&
               memcmp(connection->buffer + connection->start, "\r\n", 2) == 0) {
            connection->start += 2;
            connection->head_searched = 0;
        }
        size_t searched = connection->head_searched;
        head_end = web_buffered(connection) <= searched
                       ? NULL
                       : memmem(connection->buffer + connection->start + searched,
                                web_buffered(connection) - searched, "\r\n\r\n", 4);
        if (head_end != NULL) {
            break;
        }
        if (web_buffered(connection) > WEB_HEAD_LIMIT) {
            return 431;
        }
        connection->head_searched =
            web_buffered(connection) > 3 ? web_buffered(connection) - 3 : 0;
        web_fill(connection);
        return 0;
    }
    char *head = connection->buffer + connection->start;
    size_t head_length = (size_t)(head_end - head) + 4;
    size_t request_start = connection->start;
    if (head_length > WEB_HEAD_LIMIT) {
        return 431;
    }
    // The request line.
    char *line_end = memmem(head, head_length, "\r\n", 2);
    char *first_space = memchr(head, ' ', (size_t)(line_end - head));
    char *second_space =
        first_space == NULL ? NULL : memchr(first_space + 1, ' ', (size_t)(line_end - first_space - 1));
    if (first_space == NULL || second_space == NULL ||
        !web_is_token(head, (size_t)(first_space - head)) ||
        !web_is_plain(first_space, (size_t)(line_end - first_space), false)) {
        return 400;
    }
    request->method = web_copy(head, (size_t)(first_space - head));
    char *target = first_space + 1;
    size_t target_length = (size_t)(second_space - target);
    request->version = web_copy(second_space + 1, (size_t)(line_end - second_space - 1));
    if (strcmp(request->version, "HTTP/1.1") != 0 && strcmp(request->version, "HTTP/1.0") != 0) {
        return 505;
    }
    if (target_length == 0) {
        return 400;
    }
    // An absolute URL: keep its path.
    if (target_length > 7 && (strncmp(target, "http://", 7) == 0 || strncmp(target, "https://", 8) == 0)) {
        char *slash = memchr(target + 8, '/', target_length - 8);
        if (slash == NULL) {
            target = "/";
            target_length = 1;
        } else {
            target_length -= (size_t)(slash - target);
            target = slash;
        }
    }
    char *question = memchr(target, '?', target_length);
    size_t path_length = question == NULL ? target_length : (size_t)(question - target);
    size_t decoded;
    request->path = web_decode(target, path_length, false, &decoded);
    if (strlen(request->path) != decoded) {
        return 400;  // a NUL in the path
    }
    request->query = question == NULL ? copy_text("")
                                      : web_copy(question + 1, target_length - path_length - 1);
    // The headers.
    char *at = line_end + 2;
    while (at < head_end + 2) {
        char *end = memmem(at, (size_t)(head_end + 2 - at), "\r\n", 2);
        if (end == NULL || end == at) {
            break;
        }
        if (*at == ' ' || *at == '\t') {
            return 400;  // folded lines are not allowed
        }
        char *colon = memchr(at, ':', (size_t)(end - at));
        if (colon == NULL || colon == at || request->header_count >= 200) {
            return colon == NULL || colon == at ? 400 : 431;
        }
        char *value = colon + 1;
        while (value < end && (*value == ' ' || *value == '\t')) {
            value++;
        }
        char *value_end = end;
        while (value_end > value && (value_end[-1] == ' ' || value_end[-1] == '\t')) {
            value_end--;
        }
        request->names = realloc(request->names, (request->header_count + 1) * sizeof(char *));
        request->values = realloc(request->values, (request->header_count + 1) * sizeof(char *));
        if (request->names == NULL || request->values == NULL) {
            out_of_memory();
        }
        if (!web_is_token(at, (size_t)(colon - at)) ||
            !web_is_plain(value, (size_t)(value_end - value), true)) {
            return 400;
        }
        char *name = web_copy(at, (size_t)(colon - at));
        for (char *letter = name; *letter != '\0'; letter++) {
            *letter = (char)tolower((unsigned char)*letter);
        }
        request->names[request->header_count] = name;
        request->values[request->header_count] = web_copy(value, (size_t)(value_end - value));
        request->header_count++;
        at = end + 2;
    }
    connection->start += head_length;
    connection->http10 = strcmp(request->version, "HTTP/1.0") == 0;
    const char *connection_header = web_header(request, "connection");
    request->keep_alive = connection->http10 ? web_has_token(connection_header, "keep-alive")
                                             : !web_has_token(connection_header, "close");
    // The body.
    const char *encoding = web_header(request, "transfer-encoding");
    const char *length_text = web_header(request, "content-length");
    if (web_header_count(request, "content-length") + web_header_count(request, "transfer-encoding") >
            1 ||
        web_header_count(request, "host") > 1 || (encoding != NULL && connection->http10)) {
        return 400;
    }
    if (encoding != NULL && strcasecmp(encoding, "chunked") != 0) {
        return 501;
    }
    bool chunked = encoding != NULL;
    size_t length = 0;
    if (!chunked && length_text != NULL) {
        char *end;
        errno = 0;
        unsigned long long parsed = strtoull(length_text, &end, 10);
        if (errno != 0 || *end != '\0' || end == length_text || !isdigit((unsigned char)*length_text)) {
            return 400;
        }
        if (parsed > web_body_limit) {
            return 413;
        }
        length = (size_t)parsed;
    }
    if ((chunked || length > 0) && web_has_token(web_header(request, "expect"), "100-continue") &&
        !connection->http10 && !connection->continued) {
        static const char go_on[] = "HTTP/1.1 100 Continue\r\n\r\n";
        web_send(connection, go_on, sizeof go_on - 1);
        connection->continued = true;
    }
    if (chunked) {
        int status = 0;
        if (connection->chunks_read > 0) {
            connection->start = request_start + connection->chunks_read;
        }
        if (!web_read_chunks(connection, request_start, &status)) {
            return status;
        }
        WebText body = connection->chunks;
        connection->chunks = (WebText){0};
        request->body = body.bytes == NULL ? copy_text("") : body.bytes;
        request->body_length = body.length;
    } else {
        if (!web_need(connection, length)) {
            connection->request_length = head_length + length;
            return 0;
        }
        // Read where it is: the buffer moves only once the request has
        // been answered.
        request->body = connection->buffer + connection->start;
        request->body_length = length;
        request->body_borrowed = true;
        connection->start += length;
    }
    return 1;
}

// Reads the next request from the buffer: 1, 0 when it is not all there
// yet (the buffer is left as it was), or an HTTP status to refuse it with.
static int web_read_request(WebConnection *connection, WebRequest *request) {
    size_t start = connection->start;
    connection->incomplete = false;
    int read = web_parse_request(connection, request);
    if (read != 1 && connection->incomplete) {
        connection->start = start;
        web_request_free(request);
        memset(request, 0, sizeof *request);
        return 0;
    }
    connection->continued = false;
    connection->arriving_since = 0;
    connection->head_searched = 0;
    connection->request_length = 0;
    connection->chunks_read = 0;
    return read;
}

// ----- Calling Destrier ------------------------------------------------------------------

// Gives `text` to the program's answer function; NULL when it panicked.
static String *web_call_string(String *argument);
static void web_client_network(const char *address, char network[64]);
static int web_client_most = 1000;  // 0 for no limit
// How long a page rendered for everyone is kept (`Server(page_cache = ...)`),
// in nanoseconds: 0 for not at all.
static int64_t web_page_cache_time = 0;

static String *web_call(WebText *text) {
    return web_call_string(destrier_string_new(text->bytes == NULL ? "" : text->bytes,
                                             (int64_t)text->length));
}

static String *web_call_closure(Closure *closure, Adapter1 adapter, void *argument);

static String *web_call_string(String *argument) {
    return web_call_closure(web_answer, web_adapter, &argument);
}

// Calls `closure` (through `adapter`) with the value at `argument`, which
// it takes over; NULL when it panicked.
static String *web_call_closure(Closure *closure, Adapter1 adapter, void *argument) {
    String *result = NULL;
    Boundary here;
    here.outer = boundary;
    here.stays = stays_here;
    if (sigsetjmp(here.jump, 0) == 0) {
        boundary = &here;
        adapter(closure, argument, &result);
        boundary = here.outer;
        return result;
    }
    boundary = here.outer;
    if (is_exit(panic_message)) {
        // `exit` in a handler stops the whole server, its request undone.
        while (current_group != NULL) {
            destrier_atomic_abort();
        }
        finish_exit(panic_message);
    }
    fflush(stdout);
    const char *panicked = panic_message != NULL ? panic_message : "(no message)";
    const char *place = panic_place(panic_message);
    // `shop.dst:12 total`: the file and line alone.
    char *line = place == NULL ? NULL : strndup(place, strcspn(place, " "));
    if (log_server_on) {
        LogField fields[] = {{"panic", panicked, false}, {"at", line, false}};
        log_server_line(LOG_ERROR, "a request panicked", fields, line == NULL ? 1 : 2);
    } else {
        fprintf(stderr, "server: a request panicked: %s%s%s\n", panicked,
                line == NULL ? "" : ", at ", line == NULL ? "" : line);
    }
    free(line);
    report_panic(panicked, place);
    free(panic_message);
    panic_message = NULL;
    // Undo what the handler's open atomic groups did.
    while (current_group != NULL) {
        destrier_atomic_abort();
    }
    draining = false;
    pending_count = 0;
    return NULL;
}

static const char *web_reason(int status) {
    switch (status) {
    case 400: return "Bad Request";
    case 404: return "Not Found";
    case 413: return "Content Too Large";
    case 431: return "Request Header Fields Too Large";
    case 500: return "Internal Server Error";
    case 501: return "Not Implemented";
    case 505: return "HTTP Version Not Supported";
    default: return "Error";
    }
}

static void web_date(char *out, size_t room) {
    time_t moment = time(NULL);
    struct tm parts;
    gmtime_r(&moment, &parts);
    strftime(out, room, "%a, %d %b %Y %H:%M:%S GMT", &parts);
}

// The `date` header's value, written once a second per thread.
static _Thread_local time_t web_date_second = 0;
static _Thread_local char web_date_text[40];
static _Thread_local size_t web_date_length = 0;

static void web_add_date(WebText *text) {
    time_t moment = time(NULL);
    if (moment != web_date_second || web_date_length == 0) {
        web_date(web_date_text, sizeof web_date_text);
        web_date_length = strlen(web_date_text);
        web_date_second = moment;
    }
    web_add(text, "date: ", 6);
    web_add(text, web_date_text, web_date_length);
    web_add(text, "\r\n", 2);
}

// Sends two pieces as one: a response's head and its body, without
// copying the body after the head.
static bool web_send_two(WebConnection *connection, const char *first, size_t first_length,
                         const char *second, size_t second_length) {
    if (connection->failed) {
        return false;
    }
    if (connection->tls != NULL || second_length == 0) {
        return web_send(connection, first, first_length) &&
               (second_length == 0 || web_send(connection, second, second_length));
    }
    struct iovec pieces[2] = {
        {(void *)first, first_length},
        {(void *)second, second_length},
    };
    struct iovec *piece = pieces;
    int count = 2;
    while (count > 0) {
        struct msghdr message;
        memset(&message, 0, sizeof message);
        message.msg_iov = piece;
        message.msg_iovlen = (size_t)count;
        ssize_t sent = sendmsg(connection->socket, &message, MSG_NOSIGNAL);
        if (sent < 0) {
            if (errno == EINTR) {
                continue;
            }
            connection->failed = true;
            return false;
        }
        size_t left = (size_t)sent;
        while (count > 0 && left >= piece->iov_len) {
            left -= piece->iov_len;
            piece++;
            count--;
        }
        if (count > 0) {
            piece->iov_base = (char *)piece->iov_base + left;
            piece->iov_len -= left;
        }
    }
    return true;
}

// Adds a header line. A line break in the value, which could start another
// header, is written as a space (left out, it could join what it parted:
// `/\r/evil.com` must not become `//evil.com`).
static void web_add_header(WebText *text, const char *name, size_t name_length,
                           const char *value, size_t value_length) {
    // The usual case: nothing to leave out.
    if (memchr(name, ':', name_length) == NULL && memchr(name, '\r', name_length) == NULL &&
        memchr(name, '\n', name_length) == NULL && memchr(value, '\r', value_length) == NULL &&
        memchr(value, '\n', value_length) == NULL) {
        web_add(text, name, name_length);
        web_add(text, ": ", 2);
        web_add(text, value, value_length);
        web_add(text, "\r\n", 2);
        return;
    }
    for (size_t index = 0; index < name_length; index++) {
        char letter = name[index];
        if (letter != '\r' && letter != '\n' && letter != ':') {
            web_add(text, &letter, 1);
        }
    }
    web_add(text, ": ", 2);
    for (size_t index = 0; index < value_length; index++) {
        char letter = value[index];
        web_add(text, letter == '\r' || letter == '\n' ? " " : &letter, 1);
    }
    web_add(text, "\r\n", 2);
}

static void web_add_common_headers(WebText *text, bool keep_alive) {
    char date[64];
    web_date(date, sizeof date);
    web_add_format(text, "date: %s\r\nserver: destrier\r\n", date);
    if (!keep_alive) {
        web_add_c(text, "connection: close\r\n");
    } else {
        web_add_c(text, "connection: keep-alive\r\n");
    }
}

// A response's head as it is written: on the stack when it fits.
typedef struct WebHead {
    char room[1024];
    WebText text;
    bool has_server;
    int status;
} WebHead;

// Starts the head of a response with this status (500 when it is not one)
// and reason.
static void web_head_start(WebHead *head, int64_t status, const char *reason,
                           size_t reason_length) {
    if (status < 100 || status > 999) {
        status = 500;
    }
    head->status = (int)status;
    head->text = (WebText){head->room, 0, sizeof head->room, true};
    head->has_server = false;
    char status_line[] = "HTTP/1.1 000 ";
    status_line[9] = (char)('0' + status / 100);
    status_line[10] = (char)('0' + status / 10 % 10);
    status_line[11] = (char)('0' + status % 10);
    web_add(&head->text, status_line, sizeof status_line - 1);
    if (web_is_plain(reason, reason_length, true)) {
        web_add(&head->text, reason, reason_length);
    }
    web_add(&head->text, "\r\n", 2);
}

// Adds a header the app gave, but not those the server writes itself.
// Several cookies come joined by newlines (`with_cookie`, which takes line
// breaks out of their values); in any other header a newline is no more than
// a space.
static void web_head_header(WebHead *head, const char *name, size_t name_length,
                            const char *value, size_t value_length) {
    if ((name_length == 14 && strncasecmp(name, "content-length", 14) == 0) ||
        (name_length == 17 && strncasecmp(name, "transfer-encoding", 17) == 0) ||
        (name_length == 10 && strncasecmp(name, "connection", 10) == 0) ||
        (name_length == 4 && strncasecmp(name, "date", 4) == 0)) {
        return;
    }
    if (name_length == 6 && strncasecmp(name, "server", 6) == 0) {
        head->has_server = true;
    }
    if (name_length != 10 || strncasecmp(name, "set-cookie", 10) != 0) {
        web_add_header(&head->text, name, name_length, value, value_length);
        return;
    }
    const char *piece = value;
    const char *value_end = value + value_length;
    for (;;) {
        const char *newline = memchr(piece, '\n', (size_t)(value_end - piece));
        const char *stop = newline == NULL ? value_end : newline;
        if (stop > piece) {
            web_add_header(&head->text, name, name_length, piece, (size_t)(stop - piece));
        }
        if (newline == NULL) {
            break;
        }
        piece = newline + 1;
    }
}

// Ends the head and sends it with the body. Gives the status.
static int web_head_send(WebConnection *connection, WebHead *head, const char *body,
                         size_t body_length, bool keep_alive) {
    WebText *text = &head->text;
    int status = head->status;
    web_add_date(text);
    if (!head->has_server) {
        web_add_c(text, "server: destrier\r\n");
    }
    web_add_c(text, keep_alive ? "connection: keep-alive\r\n" : "connection: close\r\n");
    bool bodiless = status < 200 || status == 204 || status == 304;
    if (!bodiless) {
        web_add(text, "content-length: ", 16);
        web_add_number(text, body_length);
        web_add(text, "\r\n", 2);
    }
    web_add(text, "\r\n", 2);
    bool with_body = !bodiless && !connection->head_only;
    if (with_body && body_length <= 8192) {
        // A small body goes in the same buffer: one copy is less than a
        // second piece to send.
        web_add(text, body, body_length);
        with_body = false;
    }
    web_send_two(connection, text->bytes, text->length, body, with_body ? body_length : 0);
    if (!text->borrowed) {
        free(text->bytes);
    }
    return status;
}

// Sends a response written as fields (a refused websocket's). Gives its
// status.
static int web_send_response(WebConnection *connection, String *response, bool keep_alive) {
    const char *at = response->bytes;
    const char *end = response->bytes + response->length;
    const char *status_text, *reason, *headers, *body;
    size_t status_length, reason_length, headers_length, body_length;
    if (!web_read_field(&at, end, &status_text, &status_length) ||
        !web_read_field(&at, end, &reason, &reason_length) ||
        !web_read_field(&at, end, &headers, &headers_length) ||
        !web_read_field(&at, end, &body, &body_length)) {
        web_refuse(connection, 500, "Internal Server Error");
        return 500;
    }
    char status_digits[16] = {0};
    memcpy(status_digits, status_text, status_length < 15 ? status_length : 15);
    WebHead head;
    web_head_start(&head, atoi(status_digits), reason, reason_length);
    const char *header_at = headers;
    const char *headers_end = headers + headers_length;
    const char *name, *value;
    size_t name_length, value_length;
    while (web_read_field(&header_at, headers_end, &name, &name_length) &&
           web_read_field(&header_at, headers_end, &value, &value_length)) {
        web_head_header(&head, name, name_length, value, value_length);
    }
    return web_head_send(connection, &head, body, body_length, keep_alive);
}

// The request as fields, for a websocket's "open" event.
static void web_request_text(WebConnection *connection, WebRequest *request, WebText *text) {
    web_field_c(text, "request");
    char number[32];
    snprintf(number, sizeof number, "%" PRId64, connection->id);
    web_field_c(text, number);
    web_field_c(text, request->method);
    web_field_c(text, request->path);
    // The query's names and values, decoded.
    WebText query = {0};
    const char *at = request->query;
    while (*at != '\0') {
        const char *end = strchr(at, '&');
        if (end == NULL) {
            end = at + strlen(at);
        }
        if (end > at) {
            const char *equal = memchr(at, '=', (size_t)(end - at));
            const char *name_end = equal == NULL ? end : equal;
            size_t length;
            char *name = web_decode(at, (size_t)(name_end - at), true, &length);
            web_field(&query, name, length);
            free(name);
            if (equal == NULL) {
                web_field(&query, "", 0);
            } else {
                char *value = web_decode(equal + 1, (size_t)(end - equal - 1), true, &length);
                web_field(&query, value, length);
                free(value);
            }
        }
        at = *end == '\0' ? end : end + 1;
    }
    web_field(text, query.bytes == NULL ? "" : query.bytes, query.length);
    free(query.bytes);
    WebText headers = {0};
    for (size_t index = 0; index < request->header_count; index++) {
        web_field_c(&headers, request->names[index]);
        web_field_c(&headers, request->values[index]);
    }
    web_field(text, headers.bytes == NULL ? "" : headers.bytes, headers.length);
    free(headers.bytes);
    web_field_bytes(text, request->body, request->body_length);
    web_field_c(text, connection->client);
    web_field_c(text, connection->secure ? "https" : "http");
}

static void web_delete_uploads(WebConnection *connection) {
    for (size_t index = 0; index < connection->upload_count; index++) {
        unlink(connection->uploads[index]);
        free(connection->uploads[index]);
    }
    free(connection->uploads);
    connection->uploads = NULL;
    connection->upload_count = 0;
}

// ----- Forms ----------------------------------------------------------------------------

// The value of a parameter in a header (`boundary=...`, `name="..."`), as a
// copy; NULL when it is not there.
static char *web_parameter(const char *header, size_t length, const char *name) {
    size_t name_length = strlen(name);
    const char *end = header + length;
    const char *at = header;
    while (at < end) {
        const char *semicolon = memchr(at, ';', (size_t)(end - at));
        if (semicolon == NULL) {
            break;
        }
        at = semicolon + 1;
        while (at < end && (*at == ' ' || *at == '\t')) {
            at++;
        }
        if ((size_t)(end - at) > name_length && strncasecmp(at, name, name_length) == 0 &&
            at[name_length] == '=') {
            const char *value = at + name_length + 1;
            if (value < end && *value == '"') {
                value++;
                const char *close = value;
                while (close < end && *close != '"') {
                    if (*close == '\\' && close + 1 < end) {
                        close++;
                    }
                    close++;
                }
                return web_copy(value, (size_t)(close - value));
            }
            const char *stop = value;
            while (stop < end && *stop != ';' && *stop != ' ' && *stop != '\t') {
                stop++;
            }
            return web_copy(value, (size_t)(stop - value));
        }
    }
    return NULL;
}

// A part's file, written to a new temporary file; its path, or NULL.
static char *web_save_upload(const char *bytes, size_t length) {
    const char *folder = getenv("TMPDIR");
    if (folder == NULL || folder[0] == '\0') {
        folder = "/tmp";
    }
    size_t room = strlen(folder) + 32;
    char *path = allocate_bytes(room);
    snprintf(path, room, "%s/destrier-upload-XXXXXX", folder);
    int descriptor = mkstemp(path);
    if (descriptor < 0) {
        free(path);
        return NULL;
    }
    size_t written = 0;
    while (written < length) {
        ssize_t count = write(descriptor, bytes + written, length - written);
        if (count < 0 && errno == EINTR) {
            continue;
        }
        if (count <= 0) {
            close(descriptor);
            unlink(path);
            free(path);
            return NULL;
        }
        written += (size_t)count;
    }
    close(descriptor);
    return path;
}

// ----- What an uploaded file holds -----------------------------------------------------
//
// An upload's kind is read from its first bytes, never from the client's file
// name or media type: "png", "jpeg", "gif", "webp", "avif" (the images an
// `Image` takes, with their width and height), and "heic", "bmp", "svg",
// "pdf", "zip", "gz", "mp4", "mov", "m4a", "webm", "mkv", "mp3", "wav",
// "ogg", "flac", "txt"; "" for anything else.

typedef struct WebSniffed {
    const char *kind;
    const char *media_type;
    uint64_t width;
    uint64_t height;
} WebSniffed;

static uint32_t web_big32(const unsigned char *at) {
    return (uint32_t)at[0] << 24 | (uint32_t)at[1] << 16 | (uint32_t)at[2] << 8 | at[3];
}

static uint32_t web_little16(const unsigned char *at) {
    return (uint32_t)at[0] | (uint32_t)at[1] << 8;
}

static uint32_t web_little24(const unsigned char *at) {
    return (uint32_t)at[0] | (uint32_t)at[1] << 8 | (uint32_t)at[2] << 16;
}

// A JPEG's size, from its first start-of-frame segment.
static void web_jpeg_size(const unsigned char *bytes, size_t length, WebSniffed *found) {
    size_t at = 2;
    while (at + 4 <= length) {
        if (bytes[at] != 0xFF) {
            return;
        }
        unsigned char marker = bytes[at + 1];
        if (marker == 0xFF) {
            at++;  // fill byte
            continue;
        }
        if (marker == 0xD8 || marker == 0x01 || (marker >= 0xD0 && marker <= 0xD7)) {
            at += 2;
            continue;
        }
        if (marker == 0xD9 || marker == 0xDA) {
            return;  // no frame before the image data
        }
        size_t segment = (size_t)bytes[at + 2] << 8 | bytes[at + 3];
        if (segment < 2) {
            return;
        }
        bool frame = marker >= 0xC0 && marker <= 0xCF && marker != 0xC4 && marker != 0xC8 &&
                     marker != 0xCC;
        if (frame && at + 9 <= length) {
            found->height = (uint64_t)bytes[at + 5] << 8 | bytes[at + 6];
            found->width = (uint64_t)bytes[at + 7] << 8 | bytes[at + 8];
            return;
        }
        at += 2 + segment;
    }
}

// The largest `ispe` (image spatial extent) box of an AVIF or HEIF file.
static void web_heif_size(const unsigned char *bytes, size_t length, WebSniffed *found) {
    size_t limit = length < 1048576 ? length : 1048576;
    for (size_t at = 4; at + 16 <= limit; at++) {
        if (memcmp(bytes + at, "ispe", 4) == 0) {
            uint64_t width = web_big32(bytes + at + 8);
            uint64_t height = web_big32(bytes + at + 12);
            if (width * height > found->width * found->height) {
                found->width = width;
                found->height = height;
            }
        }
    }
}

// Whether the bytes are UTF-8 text with no control characters but tabs,
// line breaks and form feeds.
static bool web_is_text(const unsigned char *bytes, size_t length) {
    size_t at = 0;
    while (at < length) {
        unsigned char byte = bytes[at];
        if (byte < 0x80) {
            if ((byte < 0x20 && byte != '\t' && byte != '\n' && byte != '\r' && byte != '\f') ||
                byte == 0x7F) {
                return false;
            }
            at++;
            continue;
        }
        size_t extra = (byte & 0xE0) == 0xC0 ? 1 : (byte & 0xF0) == 0xE0 ? 2 : (byte & 0xF8) == 0xF0 ? 3 : 0;
        if (extra == 0 || byte == 0xC0 || byte == 0xC1 || byte > 0xF4) {
            return false;
        }
        if (at + extra >= length) {
            // A character cut by the end of a long file's sample is fine.
            return length >= 4096;
        }
        for (size_t index = 1; index <= extra; index++) {
            if ((bytes[at + index] & 0xC0) != 0x80) {
                return false;
            }
        }
        at += extra + 1;
    }
    return true;
}

// Whether a text file is an SVG picture: its first element is `<svg`, after
// an XML declaration, comments or a doctype.
static bool web_is_svg(const unsigned char *bytes, size_t length) {
    const char *text = (const char *)bytes;
    size_t at = 0;
    if (length >= 3 && memcmp(text, "\xEF\xBB\xBF", 3) == 0) {
        at = 3;
    }
    for (int steps = 0; steps < 64 && at < length; steps++) {
        while (at < length && isspace((unsigned char)text[at])) {
            at++;
        }
        if (at >= length || text[at] != '<') {
            return false;
        }
        if (length - at >= 4 && strncasecmp(text + at, "<svg", 4) == 0) {
            return length - at == 4 || isspace((unsigned char)text[at + 4]) || text[at + 4] == '>' ||
                   text[at + 4] == '/';
        }
        const char *close = NULL;
        if (length - at >= 4 && memcmp(text + at, "<!--", 4) == 0) {
            close = memmem(text + at, length - at, "-->", 3);
            if (close != NULL) {
                close += 2;
            }
        } else if (length - at >= 2 && (text[at + 1] == '?' || text[at + 1] == '!')) {
            close = memchr(text + at, '>', length - at);
        }
        if (close == NULL) {
            return false;
        }
        at = (size_t)(close - text) + 1;
    }
    return false;
}

static WebSniffed web_sniff(const unsigned char *bytes, size_t length) {
    WebSniffed found = {"", "application/octet-stream", 0, 0};
#define WEB_IS(offset, text) \
    (length >= (offset) + sizeof(text) - 1 && memcmp(bytes + (offset), text, sizeof(text) - 1) == 0)
    if (length == 0) {
        return found;
    }
    if (WEB_IS(0, "\x89PNG\r\n\x1A\n")) {
        found = (WebSniffed){"png", "image/png", 0, 0};
        if (WEB_IS(12, "IHDR") && length >= 24) {
            found.width = web_big32(bytes + 16);
            found.height = web_big32(bytes + 20);
        }
    } else if (WEB_IS(0, "\xFF\xD8\xFF")) {
        found = (WebSniffed){"jpeg", "image/jpeg", 0, 0};
        web_jpeg_size(bytes, length, &found);
    } else if (WEB_IS(0, "GIF87a") || WEB_IS(0, "GIF89a")) {
        found = (WebSniffed){"gif", "image/gif", 0, 0};
        if (length >= 10) {
            found.width = web_little16(bytes + 6);
            found.height = web_little16(bytes + 8);
        }
    } else if (WEB_IS(0, "RIFF") && WEB_IS(8, "WEBP")) {
        found = (WebSniffed){"webp", "image/webp", 0, 0};
        if (WEB_IS(12, "VP8 ") && length >= 30) {
            found.width = web_little16(bytes + 26) & 0x3FFF;
            found.height = web_little16(bytes + 28) & 0x3FFF;
        } else if (WEB_IS(12, "VP8L") && length >= 25) {
            uint32_t bits = (uint32_t)bytes[21] | (uint32_t)bytes[22] << 8 |
                            (uint32_t)bytes[23] << 16 | (uint32_t)bytes[24] << 24;
            found.width = (bits & 0x3FFF) + 1;
            found.height = ((bits >> 14) & 0x3FFF) + 1;
        } else if (WEB_IS(12, "VP8X") && length >= 30) {
            found.width = (uint64_t)web_little24(bytes + 24) + 1;
            found.height = (uint64_t)web_little24(bytes + 27) + 1;
        }
    } else if (WEB_IS(0, "RIFF") && WEB_IS(8, "WAVE")) {
        found = (WebSniffed){"wav", "audio/wav", 0, 0};
    } else if (WEB_IS(4, "ftyp") && length >= 12) {
        // An ISO media file: its brands say what it is.
        size_t box = web_big32(bytes);
        if (box < 16 || box > length) {
            box = length < 64 ? length : 64;
        }
        bool avif = false;
        bool heic = false;
        bool quicktime = false;
        bool audio = false;
        for (size_t at = 8; at + 4 <= box; at += 4) {
            if (at == 12) {
                continue;  // the minor version
            }
            const unsigned char *brand = bytes + at;
            if (memcmp(brand, "avif", 4) == 0 || memcmp(brand, "avis", 4) == 0) {
                avif = true;
            } else if (memcmp(brand, "heic", 4) == 0 || memcmp(brand, "heix", 4) == 0 ||
                       memcmp(brand, "mif1", 4) == 0 || memcmp(brand, "msf1", 4) == 0) {
                heic = true;
            } else if (at == 8 && memcmp(brand, "qt  ", 4) == 0) {
                quicktime = true;
            } else if (at == 8 && memcmp(brand, "M4A ", 4) == 0) {
                audio = true;
            }
        }
        if (avif) {
            found = (WebSniffed){"avif", "image/avif", 0, 0};
            web_heif_size(bytes, length, &found);
        } else if (heic) {
            found = (WebSniffed){"heic", "image/heic", 0, 0};
            web_heif_size(bytes, length, &found);
        } else if (quicktime) {
            found = (WebSniffed){"mov", "video/quicktime", 0, 0};
        } else if (audio) {
            found = (WebSniffed){"m4a", "audio/mp4", 0, 0};
        } else {
            found = (WebSniffed){"mp4", "video/mp4", 0, 0};
        }
    } else if (WEB_IS(0, "BM") && length >= 26 && web_big32(bytes + 6) == 0) {
        found = (WebSniffed){"bmp", "image/bmp", 0, 0};
        found.width = (uint64_t)(bytes[18] | bytes[19] << 8 | bytes[20] << 16 | (uint32_t)bytes[21] << 24);
        int32_t height = (int32_t)((uint32_t)bytes[22] | (uint32_t)bytes[23] << 8 |
                                   (uint32_t)bytes[24] << 16 | (uint32_t)bytes[25] << 24);
        found.height = (uint64_t)(height < 0 ? -(int64_t)height : height);
    } else if (WEB_IS(0, "%PDF-")) {
        found = (WebSniffed){"pdf", "application/pdf", 0, 0};
    } else if (WEB_IS(0, "PK\x03\x04") || WEB_IS(0, "PK\x05\x06")) {
        found = (WebSniffed){"zip", "application/zip", 0, 0};
    } else if (WEB_IS(0, "\x1F\x8B")) {
        found = (WebSniffed){"gz", "application/gzip", 0, 0};
    } else if (WEB_IS(0, "\x1A\x45\xDF\xA3")) {
        size_t head = length < 64 ? length : 64;
        if (memmem(bytes, head, "webm", 4) != NULL) {
            found = (WebSniffed){"webm", "video/webm", 0, 0};
        } else {
            found = (WebSniffed){"mkv", "video/x-matroska", 0, 0};
        }
    } else if (WEB_IS(0, "ID3") || (length >= 2 && bytes[0] == 0xFF && (bytes[1] & 0xE6) == 0xE2)) {
        found = (WebSniffed){"mp3", "audio/mpeg", 0, 0};
    } else if (WEB_IS(0, "OggS")) {
        found = (WebSniffed){"ogg", "audio/ogg", 0, 0};
    } else if (WEB_IS(0, "fLaC")) {
        found = (WebSniffed){"flac", "audio/flac", 0, 0};
    } else {
        size_t sample = length < 65536 ? length : 65536;
        if (web_is_text(bytes, sample)) {
            if (web_is_svg(bytes, sample)) {
                found = (WebSniffed){"svg", "image/svg+xml", 0, 0};
            } else {
                found = (WebSniffed){"txt", "text/plain", 0, 0};
            }
        }
    }
#undef WEB_IS
    return found;
}

// How many parts a multipart/form-data body seems to have, without reading
// them.
static size_t web_multipart_count(const char *type, const char *body, size_t length) {
    char *boundary = web_parameter(type, strlen(type), "boundary");
    size_t count = 0;
    if (boundary != NULL && boundary[0] != '\0' && strlen(boundary) <= 200) {
        char delimiter[256];
        int delimiter_length = snprintf(delimiter, sizeof delimiter, "\r\n--%s", boundary);
        const char *end = body + length;
        const char *at = body;
        while ((at = memmem(at, (size_t)(end - at), delimiter, (size_t)delimiter_length)) != NULL) {
            count++;
            at += delimiter_length;
        }
    }
    free(boundary);
    return count;
}

// Reads a multipart/form-data body into fields: for each part its name,
// "text" or "file", and its text, or for a file its name, media type, size,
// the temporary file holding it (added to `files`), and what its bytes say:
// kind, media type, width and height. False when the body
// is not one.
static bool web_multipart(const char *type, const char *body, size_t length, WebText *parts,
                          char ***files, size_t *file_count) {
    char *boundary = web_parameter(type, strlen(type), "boundary");
    if (boundary == NULL || boundary[0] == '\0' || strlen(boundary) > 200) {
        free(boundary);
        return false;
    }
    char delimiter[256];
    int delimiter_length = snprintf(delimiter, sizeof delimiter, "\r\n--%s", boundary);
    free(boundary);
    const char *end = body + length;
    // The first delimiter may start the body, without its line break.
    const char *at = NULL;
    if (length >= (size_t)delimiter_length - 2 &&
        memcmp(body, delimiter + 2, (size_t)delimiter_length - 2) == 0) {
        at = body + delimiter_length - 2;
    } else {
        const char *found = memmem(body, length, delimiter, (size_t)delimiter_length);
        if (found == NULL) {
            return false;
        }
        at = found + delimiter_length;
    }
    for (;;) {
        if (end - at >= 2 && memcmp(at, "--", 2) == 0) {
            return true;
        }
        if (end - at < 2 || memcmp(at, "\r\n", 2) != 0) {
            return false;
        }
        at += 2;
        const char *head_end = memmem(at, (size_t)(end - at), "\r\n\r\n", 4);
        if (head_end == NULL) {
            return false;
        }
        char *name = NULL;
        char *file_name = NULL;
        char *media_type = NULL;
        const char *line = at;
        while (line < head_end + 2) {
            const char *line_end = memmem(line, (size_t)(head_end + 2 - line), "\r\n", 2);
            if (line_end == NULL) {
                break;
            }
            const char *colon = memchr(line, ':', (size_t)(line_end - line));
            if (colon != NULL) {
                size_t header_length = (size_t)(colon - line);
                const char *value = colon + 1;
                while (value < line_end && (*value == ' ' || *value == '\t')) {
                    value++;
                }
                if (header_length == 19 && strncasecmp(line, "content-disposition", 19) == 0) {
                    free(name);
                    free(file_name);
                    name = web_parameter(value, (size_t)(line_end - value), "name");
                    file_name = web_parameter(value, (size_t)(line_end - value), "filename");
                } else if (header_length == 12 && strncasecmp(line, "content-type", 12) == 0) {
                    free(media_type);
                    media_type = web_copy(value, (size_t)(line_end - value));
                }
            }
            line = line_end + 2;
        }
        const char *content = head_end + 4;
        const char *next = memmem(content, (size_t)(end - content), delimiter, (size_t)delimiter_length);
        if (next == NULL) {
            free(name);
            free(file_name);
            free(media_type);
            return false;
        }
        size_t content_length = (size_t)(next - content);
        if (name != NULL && file_name == NULL) {
            web_field_c(parts, name);
            web_field_c(parts, "text");
            web_field(parts, content, content_length);
        } else if (name != NULL && (file_name[0] != '\0' || content_length > 0)) {
            // A file input left empty sends a part with no name and no bytes.
            char *path = web_save_upload(content, content_length);
            if (path != NULL) {
                *files = realloc(*files, (*file_count + 1) * sizeof(char *));
                if (*files == NULL) {
                    out_of_memory();
                }
                (*files)[(*file_count)++] = path;
                WebText upload = {0};
                web_field_c(&upload, file_name);
                web_field_c(&upload, media_type != NULL ? media_type : "application/octet-stream");
                char size[32];
                snprintf(size, sizeof size, "%zu", content_length);
                web_field_c(&upload, size);
                web_field_c(&upload, path);
                WebSniffed sniffed = web_sniff((const unsigned char *)content, content_length);
                web_field_c(&upload, sniffed.kind);
                web_field_c(&upload, sniffed.media_type);
                char width[32];
                char height[32];
                snprintf(width, sizeof width, "%llu", (unsigned long long)sniffed.width);
                snprintf(height, sizeof height, "%llu", (unsigned long long)sniffed.height);
                web_field_c(&upload, width);
                web_field_c(&upload, height);
                web_field_c(parts, name);
                web_field_c(parts, "file");
                web_field(parts, upload.bytes, upload.length);
                free(upload.bytes);
            }
        }
        free(name);
        free(file_name);
        free(media_type);
        at = next + delimiter_length;
    }
}

// ----- Shared state: rate limits and stored sessions ------------------------------------

typedef struct WebState {
    char *key;
    char *value;          // a stored session
    int64_t expires;      // Unix seconds; 0 for a rate limit
    double tokens;        // a rate limit's bucket
    int64_t last;         // nanoseconds, when the bucket was last filled
    int64_t window;       // nanoseconds
    struct WebState *next;
} WebState;

#define WEB_STATE_BUCKETS 4096
static pthread_mutex_t web_state_lock = PTHREAD_MUTEX_INITIALIZER;
static WebState *web_states[WEB_STATE_BUCKETS];
static int64_t web_state_uses = 0;

static size_t web_state_bucket(const char *key) {
    uint64_t hash = 1469598103934665603ULL;
    for (const unsigned char *at = (const unsigned char *)key; *at != '\0'; at++) {
        hash = (hash ^ *at) * 1099511628211ULL;
    }
    return (size_t)(hash % WEB_STATE_BUCKETS);
}

static WebState *web_state_find(const char *key, bool create) {
    size_t bucket = web_state_bucket(key);
    for (WebState *state = web_states[bucket]; state != NULL; state = state->next) {
        if (strcmp(state->key, key) == 0) {
            return state;
        }
    }
    if (!create) {
        return NULL;
    }
    WebState *state = allocate_bytes(sizeof(WebState));
    memset(state, 0, sizeof *state);
    state->key = copy_text(key);
    state->next = web_states[bucket];
    web_states[bucket] = state;
    return state;
}

// Forgets expired sessions and rate limits left alone long enough to be
// full again. Called with the lock held, now and then.
static void web_state_prune(int64_t nanoseconds) {
    time_t seconds = time(NULL);
    for (size_t bucket = 0; bucket < WEB_STATE_BUCKETS; bucket++) {
        WebState **link = &web_states[bucket];
        while (*link != NULL) {
            WebState *state = *link;
            bool stale = state->value != NULL ? state->expires != 0 && state->expires <= seconds
                                              : nanoseconds - state->last > state->window;
            if (stale) {
                *link = state->next;
                free(state->key);
                free(state->value);
                free(state);
            } else {
                link = &state->next;
            }
        }
    }
}

// Ends the sessions holding `value`. Called with the lock held.
static void web_state_end_sessions(const char *value) {
    for (size_t bucket = 0; bucket < WEB_STATE_BUCKETS; bucket++) {
        for (WebState *state = web_states[bucket]; state != NULL; state = state->next) {
            if (state->value != NULL && strcmp(state->value, value) == 0 &&
                strncmp(state->key, "session ", 8) == 0) {
                state->expires = 1;  // pruned later
            }
        }
    }
}

// The fields of a Destrier text, as up to `room` copies; gives how many.
static size_t web_state_arguments(String *text, char **items, size_t *lengths, size_t room) {
    const char *at = text->bytes;
    const char *end = text->bytes + text->length;
    size_t count = 0;
    const char *bytes;
    size_t length;
    while (count < room && web_read_field(&at, end, &bytes, &length)) {
        items[count] = web_copy(bytes, length);
        lengths[count] = length;
        count++;
    }
    for (size_t index = count; index < room; index++) {
        items[index] = copy_text("");
        lengths[index] = 0;
    }
    return count;
}

// ----- Background jobs ------------------------------------------------------------------

// Jobs queued in the server's memory (`job.later(...)` without a jobs
// database), by the time they are due, in Unix milliseconds; the ones
// queued first first among those due at the same time.
typedef struct WebJob {
    char *name;
    char *arguments;
    int64_t due;
    int64_t attempts;
    struct WebJob *next;
} WebJob;

static pthread_mutex_t web_jobs_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t web_jobs_changed = PTHREAD_COND_INITIALIZER;
static WebJob *web_jobs = NULL;
// Jobs kept as failed: name, arguments and failure, as fields.
static WebText web_jobs_failed = {0};
// Raised by every wake: a runner that saw it change looks again at once.
static uint64_t web_jobs_generation = 0;
static bool web_jobs_stopping = false;
static int web_jobs_running = 0;
// What `app.serve` asked for: job runners and a schedule runner.
static int web_job_workers = 0;
static bool web_job_schedules = false;
// Job runners started, and how many of them wait for a job. One starts
// with the server; another starts when a job comes and none waits, up to
// `job_workers`, so a program that seldom has jobs keeps one runner.
static int web_job_runners = 0;
static int web_jobs_idle = 0;

static void web_jobs_add_runner(bool schedules);

// Called with web_jobs_lock held, after a job came or a wake.
static void web_jobs_grow(void) {
    if (!web_jobs_stopping && web_jobs_idle == 0 && web_job_runners > 0 &&
        web_job_runners < web_job_workers) {
        web_jobs_add_runner(false);
    }
}

// Pushes made inside an atomic group, and wakes, wait for it to commit.
typedef struct WebJobHeld {
    Group *group;
    WebJob *job;  // NULL for a wake
    struct WebJobHeld *next;
} WebJobHeld;

static _Thread_local WebJobHeld *web_jobs_held = NULL;

static void web_jobs_wake(void) {
    pthread_mutex_lock(&web_jobs_lock);
    web_jobs_generation++;
    pthread_cond_broadcast(&web_jobs_changed);
    web_jobs_grow();
    pthread_mutex_unlock(&web_jobs_lock);
}

static void web_jobs_insert(WebJob *job) {
    pthread_mutex_lock(&web_jobs_lock);
    WebJob **slot = &web_jobs;
    while (*slot != NULL && (*slot)->due <= job->due) {
        slot = &(*slot)->next;
    }
    job->next = *slot;
    *slot = job;
    web_jobs_generation++;
    pthread_cond_broadcast(&web_jobs_changed);
    web_jobs_grow();
    pthread_mutex_unlock(&web_jobs_lock);
}

static void web_jobs_free(WebJob *job) {
    free(job->name);
    free(job->arguments);
    free(job);
}

static void web_jobs_hold(WebJob *job) {
    if (current_group == NULL) {
        if (job == NULL) {
            web_jobs_wake();
        } else {
            web_jobs_insert(job);
        }
        return;
    }
    WebJobHeld *held = allocate_bytes(sizeof(WebJobHeld));
    held->group = current_group;
    held->job = job;
    held->next = NULL;
    WebJobHeld **slot = &web_jobs_held;
    while (*slot != NULL) {
        slot = &(*slot)->next;
    }
    *slot = held;
}

// An atomic group ended: its jobs go to its parent, to the queue (when it
// was the outermost and committed), or away (when it was undone).
static void web_jobs_group_done(Group *group, Group *parent, bool committed) {
    WebJobHeld **slot = &web_jobs_held;
    while (*slot != NULL) {
        WebJobHeld *held = *slot;
        if (held->group != group) {
            slot = &held->next;
            continue;
        }
        if (committed && parent != NULL) {
            held->group = parent;
            slot = &held->next;
            continue;
        }
        *slot = held->next;
        if (committed) {
            if (held->job == NULL) {
                web_jobs_wake();
            } else {
                web_jobs_insert(held->job);
            }
        } else if (held->job != NULL) {
            web_jobs_free(held->job);
        }
        free(held);
    }
}

static int64_t web_number(const char *text) {
    return (int64_t)strtoll(text, NULL, 10);
}

// The `job_...` operations of `server_state`.
static String *web_jobs_state(const char *name, String *arguments) {
    char *items[4];
    size_t lengths[4];
    web_state_arguments(arguments, items, lengths, 4);
    WebText out = {0};
    char number[32];
    if (strcmp(name, "job_push") == 0) {
        // name, arguments, due, attempts
        WebJob *job = allocate_bytes(sizeof(WebJob));
        job->name = items[0];
        job->arguments = items[1];
        items[0] = items[1] = NULL;
        job->due = web_number(items[2]);
        job->attempts = web_number(items[3]);
        job->next = NULL;
        web_jobs_hold(job);
    } else if (strcmp(name, "job_wake") == 0) {
        web_jobs_hold(NULL);
    } else if (strcmp(name, "job_running") == 0) {
        // A runner took a job: when none is left waiting, another starts.
        report_working(items[0]);
        pthread_mutex_lock(&web_jobs_lock);
        web_jobs_grow();
        pthread_mutex_unlock(&web_jobs_lock);
    } else if (strcmp(name, "schedule_running") == 0) {
        report_working(items[0]);
    } else if (strcmp(name, "job_take") == 0) {
        // Gives the wait in milliseconds ("0" when one is taken), then the
        // job's id, name, arguments and attempts.
        int64_t at = web_number(items[0]);
        pthread_mutex_lock(&web_jobs_lock);
        WebJob *job = web_jobs;
        if (job != NULL && job->due <= at) {
            web_jobs = job->next;
        } else {
            job = NULL;
        }
        int64_t wait = web_jobs == NULL ? 60000 : web_jobs->due - at;
        pthread_mutex_unlock(&web_jobs_lock);
        if (job == NULL) {
            snprintf(number, sizeof number, "%lld", (long long)(wait < 1 ? 1 : wait));
            web_field_c(&out, number);
        } else {
            web_field_c(&out, "0");
            web_field_c(&out, "");
            web_field_c(&out, job->name);
            web_field_c(&out, job->arguments);
            snprintf(number, sizeof number, "%lld", (long long)job->attempts);
            web_field_c(&out, number);
            web_jobs_free(job);
        }
    } else if (strcmp(name, "job_failed") == 0) {
        pthread_mutex_lock(&web_jobs_lock);
        for (size_t index = 0; index < 3; index++) {
            web_field(&web_jobs_failed, items[index], lengths[index]);
        }
        pthread_mutex_unlock(&web_jobs_lock);
    } else if (strcmp(name, "job_failures") == 0) {
        pthread_mutex_lock(&web_jobs_lock);
        if (web_jobs_failed.bytes != NULL) {
            web_add(&out, web_jobs_failed.bytes, web_jobs_failed.length);
        }
        pthread_mutex_unlock(&web_jobs_lock);
    } else if (strcmp(name, "job_log") == 0) {
        fflush(stdout);
        fprintf(stderr, "server: %s\n", items[0]);
        // What failed for good, and why.
        if (items[1][0] != '\0') {
            report_failed(items[1], items[2]);
        }
    } else if (strcmp(name, "job_start") == 0) {
        web_job_workers = (int)web_number(items[0]);
        web_job_schedules = items[1][0] != '\0';
    }
    for (size_t index = 0; index < 4; index++) {
        free(items[index]);
    }
    String *result = destrier_string_new(out.bytes == NULL ? "" : out.bytes, (int64_t)out.length);
    free(out.bytes);
    return result;
}

// The files of `app.test`'s uploads, deleted when the program ends.
static char **web_test_uploads = NULL;
static size_t web_test_upload_count = 0;
static bool web_test_cleanup = false;

static void web_delete_test_uploads(void) {
    for (size_t index = 0; index < web_test_upload_count; index++) {
        unlink(web_test_uploads[index]);
    }
}

// What the `server` module asks of the runtime, by operation: rate limits,
// the memory session store, and reading forms and basic auth for `app.test`.
// Arguments and results are fields.
static void web_state_file(char *call, bool pages, WebText *out);
static void web_state_parts(const char *call_text, WebText *out);
#ifdef DESTRIER_FRONTEND
static const WebEmbedded *web_embedded(const char *path);
#endif

String *destrier_server_state(String *operation, String *arguments) {
    char *items[4];
    size_t lengths[4];
    web_state_arguments(arguments, items, lengths, 4);
    WebText out = {0};
    const char *name = operation->bytes;
    if (strncmp(name, "job_", 4) == 0) {
        for (size_t index = 0; index < 4; index++) {
            free(items[index]);
        }
        return web_jobs_state(name, arguments);
    }
    if (strcmp(name, "parts") == 0) {
        web_state_parts(items[0], &out);
    } else if (strcmp(name, "file") == 0) {
        web_state_file(items[0], items[1][0] == '1', &out);
    } else if (strcmp(name, "scripts") == 0) {
#ifdef DESTRIER_FRONTEND
        // The hashes of the scripts dst wrote in the page at this path: the
        // admin's or the frontend's.
        const char *path = items[0];
        bool admin = strncmp(path, "/admin", 6) == 0 && (path[6] == '\0' || path[6] == '/');
        const WebEmbedded *hashes = admin ? web_embedded("!admin-scripts") : NULL;
        if (hashes == NULL) {
            hashes = web_embedded("!scripts");
        }
        if (hashes != NULL) {
            web_add(&out, (const char *)hashes->bytes, hashes->length);
        }
#endif
    } else if (strcmp(name, "layered") == 0) {
        web_layered = true;
    } else if (strcmp(name, "personal") == 0) {
        web_personal_pages = true;
    } else if (strcmp(name, "network") == 0) {
        // What limits count an address as.
        char network[64];
        web_client_network(items[0], network);
        web_add_c(&out, network);
    } else if (strcmp(name, "connections") == 0) {
        web_client_most = atoi(items[0]);
    } else if (strcmp(name, "page_cache") == 0) {
        web_page_cache_time = atoll(items[0]) * 1000000;
    } else if (strcmp(name, "proxies") == 0) {
        web_proxies = atoi(items[0]);
    } else if (strcmp(name, "behind") == 0) {
        // For `app.test`: the client and scheme told by trusted proxies.
        char client[64] = "";
        bool secure = strcmp(items[3], "https") == 0;
        web_behind(items[1][0] == '\0' ? NULL : items[1], items[2][0] == '\0' ? NULL : items[2],
                   atoi(items[0]), client, &secure);
        web_field_c(&out, client);
        web_field_c(&out, secure ? "https" : "http");
    } else if (strcmp(name, "rate") == 0) {
        // A bucket of `limit` requests, filling again over `window`
        // milliseconds. Gives whether this one may go, how many are left,
        // the seconds until it is full and until the next may go. A fourth
        // argument is how many are taken at once (0: none, to look).
        double amount = items[3][0] == '\0' ? 1 : atof(items[3]);
        double limit = atof(items[1]);
        int64_t window = (int64_t)(atof(items[2]) * 1e6);
        if (limit < 1) {
            limit = 1;
        }
        if (window < 1) {
            window = 1;
        }
        int64_t nanoseconds = now();
        pthread_mutex_lock(&web_state_lock);
        if (++web_state_uses % 4096 == 0) {
            web_state_prune(nanoseconds);
        }
        WebState *state = web_state_find(items[0], false);
        if (state == NULL) {
            state = web_state_find(items[0], true);
            state->tokens = limit;
            state->last = nanoseconds;
        }
        state->window = window;
        double rate = limit / (double)window;  // per nanosecond
        state->tokens += (double)(nanoseconds - state->last) * rate;
        if (state->tokens > limit) {
            state->tokens = limit;
        }
        state->last = nanoseconds;
        bool allowed = state->tokens >= amount;
        if (allowed) {
            state->tokens -= amount;
        }
        double tokens = state->tokens;
        pthread_mutex_unlock(&web_state_lock);
        char number[64];
        web_field_c(&out, allowed ? "1" : "");
        snprintf(number, sizeof number, "%lld", (long long)tokens);
        web_field_c(&out, number);
        snprintf(number, sizeof number, "%lld", (long long)ceil((limit - tokens) / rate / 1e9));
        web_field_c(&out, number);
        snprintf(number, sizeof number, "%lld",
                 allowed ? 0LL : (long long)ceil((amount - tokens) / rate / 1e9));
        web_field_c(&out, number);
    } else if (strcmp(name, "store_get") == 0) {
        pthread_mutex_lock(&web_state_lock);
        char key[512];
        snprintf(key, sizeof key, "session %s", items[0]);
        WebState *state = web_state_find(key, false);
        if (state != NULL && state->value != NULL &&
            (state->expires == 0 || state->expires > time(NULL))) {
            web_field_c(&out, state->value);
        }
        pthread_mutex_unlock(&web_state_lock);
    } else if (strcmp(name, "store_put") == 0) {
        pthread_mutex_lock(&web_state_lock);
        if (++web_state_uses % 4096 == 0) {
            web_state_prune(now());
        }
        char key[512];
        snprintf(key, sizeof key, "session %s", items[0]);
        WebState *state = web_state_find(key, true);
        free(state->value);
        state->value = copy_text(items[1]);
        state->expires = atoll(items[2]);
        pthread_mutex_unlock(&web_state_lock);
    } else if (strcmp(name, "store_delete") == 0) {
        pthread_mutex_lock(&web_state_lock);
        char key[512];
        snprintf(key, sizeof key, "session %s", items[0]);
        WebState *state = web_state_find(key, false);
        if (state != NULL && state->value != NULL) {
            state->expires = 1;  // pruned later
        }
        pthread_mutex_unlock(&web_state_lock);
    } else if (strcmp(name, "store_delete_all") == 0) {
        // Every session that holds this value.
        pthread_mutex_lock(&web_state_lock);
        web_state_end_sessions(items[0]);
        pthread_mutex_unlock(&web_state_lock);
    } else if (strcmp(name, "multipart") == 0) {
        // For `app.test`: the parts of a multipart body given as text. Its
        // files are deleted when the program ends.
        char **files = NULL;
        size_t file_count = 0;
        // Destrier strings have no `\r`: a test's body may break its lines
        // with `\n` alone.
        char *body = items[1];
        size_t body_length = lengths[1];
        if (memmem(body, body_length, "\r\n", 2) == NULL) {
            WebText crlf = {0};
            for (size_t index = 0; index < body_length; index++) {
                if (body[index] == '\n') {
                    web_add(&crlf, "\r\n", 2);
                } else {
                    web_add(&crlf, body + index, 1);
                }
            }
            free(items[1]);
            items[1] = crlf.bytes == NULL ? copy_text("") : crlf.bytes;
            body = items[1];
            body_length = crlf.length;
        }
        bool read = web_multipart(items[0], body, body_length, &out, &files, &file_count);
        pthread_mutex_lock(&web_state_lock);
        for (size_t index = 0; index < file_count; index++) {
            web_test_uploads = realloc(web_test_uploads, (web_test_upload_count + 1) * sizeof(char *));
            if (web_test_uploads == NULL) {
                out_of_memory();
            }
            web_test_uploads[web_test_upload_count++] = files[index];
        }
        if (!web_test_cleanup) {
            web_test_cleanup = true;
            atexit(web_delete_test_uploads);
        }
        pthread_mutex_unlock(&web_state_lock);
        if (!read) {
            free(out.bytes);
            out = (WebText){0};
        }
        free(files);
    } else if (strcmp(name, "form") == 0) {
        // An application/x-www-form-urlencoded body: names and values.
        const char *at = items[0];
        while (*at != '\0') {
            const char *stop = strchr(at, '&');
            if (stop == NULL) {
                stop = at + strlen(at);
            }
            if (stop > at) {
                const char *equal = memchr(at, '=', (size_t)(stop - at));
                const char *name_end = equal == NULL ? stop : equal;
                size_t length;
                char *decoded = web_decode(at, (size_t)(name_end - at), true, &length);
                web_field(&out, decoded, length);
                free(decoded);
                if (equal == NULL) {
                    web_field(&out, "", 0);
                } else {
                    decoded = web_decode(equal + 1, (size_t)(stop - equal - 1), true, &length);
                    web_field(&out, decoded, length);
                    free(decoded);
                }
            }
            at = *stop == '\0' ? stop : stop + 1;
        }
    } else if (strcmp(name, "unbase64") == 0) {
        // Basic auth's `user:password`.
        size_t length = lengths[0];
        unsigned char *decoded = allocate_bytes(length + 1);
        size_t written = 0;
        uint32_t group = 0;
        int bits = 0;
        bool fits = true;
        for (size_t index = 0; index < length && fits; index++) {
            char c = items[0][index];
            int value = c >= 'A' && c <= 'Z'   ? c - 'A'
                        : c >= 'a' && c <= 'z' ? c - 'a' + 26
                        : c >= '0' && c <= '9' ? c - '0' + 52
                        : c == '+'             ? 62
                        : c == '/'             ? 63
                        : c == '='             ? -2
                                               : -1;
            if (value == -2) {
                break;
            }
            if (value < 0) {
                fits = false;
                break;
            }
            group = (group << 6) | (uint32_t)value;
            bits += 6;
            if (bits >= 8) {
                bits -= 8;
                decoded[written++] = (unsigned char)(group >> bits);
            }
        }
        if (fits && destrier_utf8_valid((const char *)decoded, written)) {
            web_field(&out, (const char *)decoded, written);
        }
        free(decoded);
    }
    for (size_t index = 0; index < 4; index++) {
        free(items[index]);
    }
    String *result = destrier_string_new(out.bytes == NULL ? "" : out.bytes, (int64_t)out.length);
    free(out.bytes);
    return result;
}

// ----- Static files ---------------------------------------------------------------------

static const char *web_media_type(const char *path) {
    static const char *const types[][2] = {
        {".html", "text/html; charset=utf-8"},
        {".htm", "text/html; charset=utf-8"},
        {".css", "text/css; charset=utf-8"},
        {".js", "text/javascript; charset=utf-8"},
        {".mjs", "text/javascript; charset=utf-8"},
        {".json", "application/json"},
        {".webmanifest", "application/manifest+json"},
        {".map", "application/json"},
        {".txt", "text/plain; charset=utf-8"},
        {".md", "text/markdown; charset=utf-8"},
        {".csv", "text/csv; charset=utf-8"},
        {".xml", "application/xml"},
        {".svg", "image/svg+xml"},
        {".png", "image/png"},
        {".jpg", "image/jpeg"},
        {".jpeg", "image/jpeg"},
        {".gif", "image/gif"},
        {".webp", "image/webp"},
        {".avif", "image/avif"},
        {".ico", "image/x-icon"},
        {".woff", "font/woff"},
        {".woff2", "font/woff2"},
        {".ttf", "font/ttf"},
        {".otf", "font/otf"},
        {".wasm", "application/wasm"},
        {".pdf", "application/pdf"},
        {".zip", "application/zip"},
        {".gz", "application/gzip"},
        {".mp3", "audio/mpeg"},
        {".wav", "audio/wav"},
        {".mp4", "video/mp4"},
        {".webm", "video/webm"},
        {".heic", "image/heic"},
        {".bmp", "image/bmp"},
        {".mov", "video/quicktime"},
        {".mkv", "video/x-matroska"},
        {".m4a", "audio/mp4"},
        {".ogg", "audio/ogg"},
        {".flac", "audio/flac"},
    };
    const char *dot = strrchr(path, '.');
    const char *slash = strrchr(path, '/');
    if (dot != NULL && (slash == NULL || dot > slash)) {
        for (size_t index = 0; index < sizeof types / sizeof types[0]; index++) {
            if (strcasecmp(dot, types[index][0]) == 0) {
                return types[index][1];
            }
        }
    }
    return "application/octet-stream";
}

// While a page's route is answered: the answer depends on the request's
// `Accept` (see web_page_route), which its `vary` then says.
static _Thread_local bool web_vary_accept = false;

// ----- Files: caches and compression ---------------------------------------------------

// A file about to be sent.
typedef struct WebFile {
    const char *media;
    int status;  // 304 once the client is known to have it
    long long length;
    char tag[64];       // its `etag`, without the quotes
    char modified[64];  // `last-modified`; empty for none
    bool packed;        // sent compressed (gzip)
    bool varies;        // whether it is sent compressed depends on the client
    bool guarded;       // the browser takes it for what its name says
    bool picture;       // it runs no script
    bool ranges;        // parts of it may be asked for
    long long from;     // where the part sent (206) starts
    long long whole;    // the file's length, when `length` is a part's
} WebFile;

// Whether the client takes gzip (`accept-encoding`).
static bool web_accepts_gzip(WebRequest *request) {
    const char *at = web_header(request, "accept-encoding");
    while (at != NULL && *at != '\0') {
        while (*at == ' ' || *at == '\t' || *at == ',') {
            at++;
        }
        size_t length = strcspn(at, ",; \t");
        size_t whole = strcspn(at, ",");
        if (length == 4 && strncasecmp(at, "gzip", 4) == 0) {
            // `gzip;q=0` refuses it.
            for (size_t index = length; index + 1 < whole; index++) {
                if ((at[index] == 'q' || at[index] == 'Q') && at[index + 1] == '=') {
                    size_t digits = strspn(at + index + 2, "0. ");
                    return index + 2 + digits < whole;
                }
            }
            return true;
        }
        at += whole;
    }
    return false;
}

// Whether the client has the file: its `if-none-match` names `tag`, or,
// without one, its `if-modified-since` is the date it was given.
static bool web_has_file(WebRequest *request, const char *tag, const char *modified) {
    const char *at = web_header(request, "if-none-match");
    if (at == NULL) {
        const char *since = web_header(request, "if-modified-since");
        return since != NULL && modified[0] != '\0' && strcmp(since, modified) == 0;
    }
    size_t length = strlen(tag);
    while (*at != '\0') {
        while (*at == ' ' || *at == '\t' || *at == ',') {
            at++;
        }
        if (*at == '*') {
            return true;
        }
        if (strncmp(at, "W/", 2) == 0) {
            at += 2;
        }
        if (*at == '"' && strncmp(at + 1, tag, length) == 0 && at[1 + length] == '"') {
            return true;
        }
        at += strcspn(at, ",");
    }
    return false;
}

// What `Server(cache_control = ...)` says of `path`: the longest path of its
// that fits.
static const char *web_cache_rule(const char *path) {
    const char *rule = "no-cache";
    size_t best = 0;
    for (size_t index = 0; index + 1 < web_caches.count; index += 2) {
        const char *prefix = web_caches.items[index];
        size_t length = strlen(prefix);
        while (length > 0 && prefix[length - 1] == '/') {
            length--;
        }
        if (strncmp(path, prefix, length) == 0 && (path[length] == '/' || path[length] == '\0') &&
            length >= best) {
            best = length;
            rule = web_caches.items[index + 1];
        }
    }
    return rule;
}

// Sends the head of `file`: a 304 (setting its status) when the client has
// it. Whether it was sent.
static bool web_send_file_head(WebConnection *connection, WebRequest *request, WebFile *file,
                               bool keep_alive) {
    if (file->packed) {
        // Another tag: a cache tells the two apart.
        snprintf(file->tag + strlen(file->tag), sizeof file->tag - strlen(file->tag), "-gzip");
    }
    if ((file->status == 200 || file->status == 206) && web_has_file(request, file->tag, file->modified)) {
        file->status = 304;
    }
    WebText head = {0};
    web_add_format(&head, "HTTP/1.1 %d %s\r\n", file->status,
                   file->status == 200   ? "OK"
                   : file->status == 206 ? "Partial Content"
                   : file->status == 304 ? "Not Modified"
                   : file->status == 416 ? "Range Not Satisfiable"
                                         : "Not Found");
    if (file->status == 206) {
        web_add_format(&head, "content-range: bytes %lld-%lld/%lld\r\n", file->from,
                       file->from + file->length - 1, file->whole);
    } else if (file->status == 416) {
        web_add_format(&head, "content-range: bytes */%lld\r\n", file->whole);
    }
    if (file->ranges && file->status != 304) {
        web_add_c(&head, "accept-ranges: bytes\r\n");
    }
    if (file->status != 304) {
        web_add_format(&head, "content-type: %s\r\ncontent-length: %lld\r\n", file->media,
                       file->length);
        if (file->packed) {
            web_add_c(&head, "content-encoding: gzip\r\n");
        }
    }
    if (file->status == 200 || file->status == 206 || file->status == 304) {
        web_add_format(&head, "etag: \"%s\"\r\n", file->tag);
    }
    const char *rule = web_cache_rule(request->path);
    web_add_header(&head, "cache-control", 13, rule, strlen(rule));
    if (file->modified[0] != '\0') {
        web_add_format(&head, "last-modified: %s\r\n", file->modified);
    }
    if (web_vary_accept || file->varies) {
        web_add_format(&head, "vary: %s%s%s\r\n", web_vary_accept ? "accept" : "",
                       web_vary_accept && file->varies ? ", " : "",
                       file->varies ? "accept-encoding" : "");
    }
    if (file->guarded) {
        // A browser takes a served file for what its name says.
        web_add_c(&head, "x-content-type-options: nosniff\r\n");
    }
    if (file->picture) {
        web_add_c(&head, "content-security-policy: default-src 'none'; style-src 'unsafe-inline'; "
                         "img-src data:; sandbox\r\n");
    }
    web_add_common_headers(&head, keep_alive);
    web_add(&head, "\r\n", 2);
    bool sent = web_send_text(connection, &head);
    free(head.bytes);
    return sent;
}

// The part of a file's last change below a second, where the system tells.
static long web_modified_nanoseconds(const struct stat *information) {
#if defined(__APPLE__)
    return information->st_mtimespec.tv_nsec;
#elif defined(__linux__)
    return information->st_mtim.tv_nsec;
#else
    (void)information;
    return 0;
#endif
}

#ifdef DESTRIER_FRONTEND
// ----- Pages rendered per request ------------------------------------------------
//
// The page's program, built natively too (`!renderer`), renders a path's
// HTML: run with DESTRIER_PAGE_RENDER=<path>, it prints the head's HTML on
// its lines (the head's line count first), then the view's, after making its first fetches against this
// server (DESTRIER_PAGE_BASE). That goes into the page (`!page`, \x01 for the
// head, \x02 for the view). Search engines and link previews then see the
// content; the program in the browser takes over from there.

#ifndef DESTRIER_WINDOWS
#include <spawn.h>
#include <sys/wait.h>

extern char **environ;
#endif

// How long one rendering may take before the page is served as built.
#define WEB_RENDER_MILLISECONDS 5000

static char web_base[128];
static pthread_mutex_t web_renderer_lock = PTHREAD_MUTEX_INITIALIZER;
static char web_renderer_path[300];
// 0 not written yet, 1 written, -1 cannot be written.
static int web_renderer_state = 0;

static const WebEmbedded *web_embedded(const char *path) {
    for (size_t index = 0; index < destrier_frontend_count; index++) {
        if (strcmp(destrier_frontend_files[index].path, path) == 0) {
            return &destrier_frontend_files[index];
        }
    }
    return NULL;
}

static void web_renderer_remove(void) {
    if (web_renderer_state == 1) {
        unlink(web_renderer_path);
    }
}

// Writes the renderer to a temporary file, once. Gives whether it is there.
static bool web_renderer_ready(const WebEmbedded *renderer) {
    pthread_mutex_lock(&web_renderer_lock);
    if (web_renderer_state == 0) {
#ifdef DESTRIER_WINDOWS
        // Windows starts only a file named .exe, from its temporary folder.
        char folder[MAX_PATH + 1];
        DWORD length = GetTempPathA(sizeof folder, folder);
        int file = -1;
        for (int attempt = 0; attempt < 100 && file < 0 && length > 0 && length < 240;
             attempt++) {
            snprintf(web_renderer_path, sizeof web_renderer_path, "%sdestrier-page-%lu-%d.exe",
                     folder, (unsigned long)GetCurrentProcessId(), attempt);
            file = open(web_renderer_path, O_WRONLY | O_CREAT | O_EXCL, 0700);
        }
#else
        const char *folder = getenv("TMPDIR");
        snprintf(web_renderer_path, sizeof web_renderer_path, "%s/destrier-page-XXXXXX",
                 folder != NULL && strlen(folder) < 200 ? folder : "/tmp");
        int file = mkstemp(web_renderer_path);
#endif
        bool written = file >= 0;
        size_t done = 0;
        while (written && done < renderer->length) {
            ssize_t wrote = write(file, renderer->bytes + done, renderer->length - done);
            if (wrote <= 0) {
                written = false;
            } else {
                done += (size_t)wrote;
            }
        }
        if (file >= 0) {
#ifndef DESTRIER_WINDOWS
            written = written && fchmod(file, 0700) == 0;
#endif
            close(file);
        }
        if (written) {
            web_renderer_state = 1;
            atexit(web_renderer_remove);
        } else {
            if (file >= 0) {
                unlink(web_renderer_path);
            }
            fprintf(stderr, "server: cannot write the page's renderer (%s): pages are served "
                            "as built\n", strerror(errno));
            web_renderer_state = -1;
        }
    }
    bool ready = web_renderer_state == 1;
    pthread_mutex_unlock(&web_renderer_lock);
    return ready;
}

// The `language` cookie's `name=value` in a `cookie` header, or NULL.
static const char *web_language_cookie(const char *cookies, size_t *length) {
    for (const char *at = cookies; at != NULL && *at != '\0';) {
        while (*at == ' ' || *at == ';') {
            at++;
        }
        const char *end = strchr(at, ';');
        size_t size = end == NULL ? strlen(at) : (size_t)(end - at);
        if (size > 9 && strncmp(at, "language=", 9) == 0) {
            *length = size;
            return at;
        }
        at = end;
    }
    return NULL;
}

// Renderers kept running (DESTRIER_PAGE_RENDER=?serve, see runtime.c,
// page_serve): each renders one request at a time, and a request waits for
// one to be free. They start when pages are first asked for, up to
// DESTRIER_PAGE_RENDERERS of them (by default one per thread of the
// program, at least two and at most WEB_RENDERERS_MOST): starting a program
// per request cost more than the rendering itself (loading it, its HTTP
// library, a new connection to this server), and as many programs as
// requests in progress.
//
// Each renderer runs on DESTRIER_PAGE_THREADS threads (1 by default): the
// server already renders several pages at once with several renderers, one
// thread renders a page fastest (no hand-offs), and every thread of a
// program keeps memory of its own. A renderer with the server's thread
// count took 23 MB on 32 threads and 28 MB on 128, against 12 MB on one.
typedef struct {
    pid_t pid;  // 0 when there is none, -1 while it starts
    int to;     // its standard input
    int from;   // its answers (its descriptor 3)
    bool busy;
    int64_t used;  // when it last finished a render (now())
} WebRenderer;

// A renderer left without a request for this long stops, so that a site
// whose visitors went away gives the memory back.
#define WEB_RENDERER_REST_SECONDS 60

// The most renderers kept by default (DESTRIER_PAGE_RENDERERS sets another
// number): past this, more renderers gain little (each renders a page in a
// few milliseconds) and cost a program's memory each.
#define WEB_RENDERERS_MOST 4

// A positive whole number from the environment variable `name`, or
// `otherwise`.
static int web_setting(const char *name, int otherwise) {
    const char *text = getenv(name);
    long value = text != NULL ? strtol(text, NULL, 10) : 0;
    return value > 0 && value < 4096 ? (int)value : otherwise;
}

static WebRenderer *web_renderers = NULL;
static int web_renderer_most = 0;
static pthread_cond_t web_renderer_free = PTHREAD_COND_INITIALIZER;

#ifdef DESTRIER_WINDOWS
// Windows: the renderer's input and answers are anonymous pipes; it finds
// its answers' pipe by the handle in DESTRIER_PAGE_ANSWERS (Windows has no
// descriptor 3 to give it), and its own prints go to NUL.
static bool web_renderer_start(WebRenderer *renderer) {
    SECURITY_ATTRIBUTES inherited = {sizeof inherited, NULL, TRUE};
    HANDLE in_read, in_write, out_read, out_write;
    if (!CreatePipe(&in_read, &in_write, &inherited, 0)) {
        return false;
    }
    if (!CreatePipe(&out_read, &out_write, &inherited, 0)) {
        CloseHandle(in_read);
        CloseHandle(in_write);
        return false;
    }
    // This program's ends stay here.
    SetHandleInformation(in_write, HANDLE_FLAG_INHERIT, 0);
    SetHandleInformation(out_read, HANDLE_FLAG_INHERIT, 0);
    HANDLE nothing = CreateFileA("NUL", GENERIC_WRITE, FILE_SHARE_WRITE, &inherited,
                                 OPEN_EXISTING, 0, NULL);
    // Its environment: this one's, without DESTRIER_PAGE_*, and its own.
    char *current = GetEnvironmentStringsA();
    WebText block = {0};
    for (char *entry = current; entry != NULL && *entry != '\0'; entry += strlen(entry) + 1) {
        if (strncmp(entry, "DESTRIER_PAGE_", 14) != 0 &&
            strncmp(entry, "DESTRIER_THREADS=", 17) != 0) {
            web_add(&block, entry, strlen(entry) + 1);
        }
    }
    if (current != NULL) {
        FreeEnvironmentStringsA(current);
    }
    web_add_format(&block, "DESTRIER_PAGE_RENDER=?serve%c", 0);
    web_add_format(&block, "DESTRIER_PAGE_BASE=%s%c", web_base, 0);
    web_add_format(&block, "DESTRIER_THREADS=%d%c", web_setting("DESTRIER_PAGE_THREADS", 1), 0);
    web_add_format(&block, "DESTRIER_PAGE_ANSWERS=%llu%c",
                   (unsigned long long)(uintptr_t)out_write, 0);
    web_add(&block, "", 1);
    // Its standard error is this program's, as a handle it may take.
    HANDLE said = NULL;
    if (!DuplicateHandle(GetCurrentProcess(), GetStdHandle(STD_ERROR_HANDLE), GetCurrentProcess(),
                         &said, 0, TRUE, DUPLICATE_SAME_ACCESS)) {
        said = NULL;
    }
    // It takes these handles and no others. Any handle a started program may
    // take at that moment would go along otherwise: a connection just
    // accepted, not yet marked as this program's own, whose visitor then
    // waited for an end that came only once the renderer stopped; or the
    // pipes of another renderer starting.
    HANDLE taken[4] = {in_read, out_write};
    DWORD count = 2;
    if (nothing != INVALID_HANDLE_VALUE) {
        taken[count++] = nothing;
    }
    if (said != NULL) {
        taken[count++] = said;
    }
    SIZE_T room = 0;
    InitializeProcThreadAttributeList(NULL, 1, 0, &room);
    LPPROC_THREAD_ATTRIBUTE_LIST list = malloc(room);
    if (list == NULL) {
        out_of_memory();
    }
    BOOL started = InitializeProcThreadAttributeList(list, 1, 0, &room);
    bool listed = started;
    started = started && UpdateProcThreadAttribute(list, 0, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
                                                   taken, count * sizeof(HANDLE), NULL, NULL);
    STARTUPINFOEXA start;
    memset(&start, 0, sizeof start);
    start.StartupInfo.cb = sizeof start;
    start.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    start.StartupInfo.hStdInput = in_read;
    start.StartupInfo.hStdOutput = nothing;
    start.StartupInfo.hStdError = said;
    start.lpAttributeList = list;
    PROCESS_INFORMATION process;
    char command[MAX_PATH + 3];
    snprintf(command, sizeof command, "\"%s\"", web_renderer_path);
    started = started && CreateProcessA(web_renderer_path, command, NULL, NULL, TRUE,
                                        CREATE_NO_WINDOW | EXTENDED_STARTUPINFO_PRESENT,
                                        block.bytes, NULL, &start.StartupInfo, &process);
    if (listed) {
        DeleteProcThreadAttributeList(list);
    }
    free(list);
    free(block.bytes);
    CloseHandle(in_read);
    CloseHandle(out_write);
    if (nothing != INVALID_HANDLE_VALUE) {
        CloseHandle(nothing);
    }
    if (said != NULL) {
        CloseHandle(said);
    }
    if (!started) {
        CloseHandle(in_write);
        CloseHandle(out_read);
        errno = ENOENT;
        return false;
    }
    CloseHandle(process.hThread);
    renderer->pid = (pid_t)(intptr_t)process.hProcess;
    renderer->to = _open_osfhandle((intptr_t)in_write, _O_BINARY);
    renderer->from = _open_osfhandle((intptr_t)out_read, _O_BINARY | _O_RDONLY);
    return true;
}

// Whether the renderer's answers can be read within `milliseconds` (or its
// pipe closed, which a read then says): 1, else 0.
static int web_renderer_readable(int descriptor, int milliseconds) {
    HANDLE pipe = (HANDLE)_get_osfhandle(descriptor);
    for (int waited = 0;; waited++) {
        DWORD available = 0;
        if (!PeekNamedPipe(pipe, NULL, 0, NULL, &available, NULL) || available > 0) {
            return 1;
        }
        if (waited >= milliseconds) {
            return 0;
        }
        Sleep(1);
    }
}
#else
// Starts a renderer in `renderer` (marked as starting); false when it
// cannot be started.
static bool web_renderer_start(WebRenderer *renderer) {
    size_t count = 0;
    while (environ[count] != NULL) {
        count++;
    }
    char **environment = calloc(count + 4, sizeof(char *));
    size_t used = 0;
    for (size_t index = 0; index < count; index++) {
        if (strncmp(environ[index], "DESTRIER_PAGE_", 14) != 0 &&
            strncmp(environ[index], "DESTRIER_THREADS=", 17) != 0) {
            environment[used++] = environ[index];
        }
    }
    char base[sizeof web_base + 32];
    snprintf(base, sizeof base, "DESTRIER_PAGE_BASE=%s", web_base);
    char threads[48];
    snprintf(threads, sizeof threads, "DESTRIER_THREADS=%d", web_setting("DESTRIER_PAGE_THREADS", 1));
    environment[used++] = "DESTRIER_PAGE_RENDER=?serve";
    environment[used++] = base;
    environment[used++] = threads;
    environment[used] = NULL;
    int in[2], out[2];
    if (pipe(in) != 0) {
        free(environment);
        return false;
    }
    if (pipe(out) != 0) {
        close(in[0]);
        close(in[1]);
        free(environment);
        return false;
    }
    for (int index = 0; index < 2; index++) {
        web_close_on_exec(in[index]);
        web_close_on_exec(out[index]);
    }
    // Its answers go to descriptor 3: a descriptor that is 3 already would
    // keep its close-on-exec, so it moves.
    if (out[1] == 3) {
        int moved = fcntl(out[1], F_DUPFD_CLOEXEC, 10);
        close(out[1]);
        out[1] = moved;
    }
    posix_spawn_file_actions_t actions;
    posix_spawn_file_actions_init(&actions);
    posix_spawn_file_actions_adddup2(&actions, in[0], 0);
    posix_spawn_file_actions_adddup2(&actions, out[1], 3);
    posix_spawn_file_actions_addopen(&actions, 1, "/dev/null", O_WRONLY, 0);
    char *arguments[] = {web_renderer_path, NULL};
    pid_t child = 0;
    int spawned = out[1] < 0 ? -1
                             : posix_spawn(&child, web_renderer_path, &actions, NULL, arguments,
                                           environment);
    posix_spawn_file_actions_destroy(&actions);
    free(environment);
    close(in[0]);
    if (out[1] >= 0) {
        close(out[1]);
    }
    if (spawned != 0) {
        close(in[1]);
        close(out[0]);
        return false;
    }
    renderer->pid = child;
    renderer->to = in[1];
    renderer->from = out[0];
    return true;
}
#endif

// Stops a renderer that failed or took too long.
static void web_renderer_stop(WebRenderer *renderer) {
    kill(renderer->pid, SIGKILL);
    close(renderer->to);
    close(renderer->from);
    while (waitpid(renderer->pid, NULL, 0) < 0 && errno == EINTR) {
    }
    renderer->pid = 0;
}

// A free renderer, marked busy, or NULL when none can be started.
static WebRenderer *web_renderer_take(void) {
    pthread_mutex_lock(&web_renderer_lock);
    if (web_renderers == NULL) {
        int most = thread_count < WEB_RENDERERS_MOST ? thread_count : WEB_RENDERERS_MOST;
        web_renderer_most = web_setting("DESTRIER_PAGE_RENDERERS", most > 2 ? most : 2);
        web_renderers = calloc((size_t)web_renderer_most, sizeof(WebRenderer));
    }
    for (;;) {
        WebRenderer *empty = NULL;
        for (int index = 0; index < web_renderer_most; index++) {
            WebRenderer *renderer = &web_renderers[index];
            if (renderer->pid > 0 && !renderer->busy) {
                renderer->busy = true;
                pthread_mutex_unlock(&web_renderer_lock);
                return renderer;
            }
            if (renderer->pid == 0 && empty == NULL) {
                empty = renderer;
            }
        }
        if (empty != NULL) {
            empty->pid = -1;
            empty->busy = true;
            pthread_mutex_unlock(&web_renderer_lock);
            bool started = web_renderer_start(empty);
            pthread_mutex_lock(&web_renderer_lock);
            if (started) {
                pthread_mutex_unlock(&web_renderer_lock);
                return empty;
            }
            empty->pid = 0;
            empty->busy = false;
            pthread_cond_signal(&web_renderer_free);
            pthread_mutex_unlock(&web_renderer_lock);
            fprintf(stderr, "server: cannot start the page's renderer (%s): served as built\n",
                    strerror(errno));
            return NULL;
        }
        pthread_cond_wait(&web_renderer_free, &web_renderer_lock);
    }
}

// Gives a renderer back; one that failed is stopped first.
static void web_renderer_give(WebRenderer *renderer, bool worked) {
    if (!worked) {
        web_renderer_stop(renderer);
    }
    pthread_mutex_lock(&web_renderer_lock);
    renderer->busy = false;
    renderer->used = now();
    pthread_cond_signal(&web_renderer_free);
    pthread_mutex_unlock(&web_renderer_lock);
}

// Stops the renderers that rendered nothing for a while (see
// WEB_RENDERER_REST_SECONDS). Called every second by the server's main
// thread.
static void web_renderers_rest(void) {
    int64_t limit = now() - (int64_t)WEB_RENDERER_REST_SECONDS * 1000000000LL;
    pthread_mutex_lock(&web_renderer_lock);
    for (int index = 0; index < web_renderer_most; index++) {
        WebRenderer *renderer = &web_renderers[index];
        if (renderer->pid > 0 && !renderer->busy && renderer->used < limit) {
            // Its end of input closes: it stops by itself.
            close(renderer->to);
            close(renderer->from);
            while (waitpid(renderer->pid, NULL, 0) < 0 && errno == EINTR) {
            }
            renderer->pid = 0;
        }
    }
    pthread_mutex_unlock(&web_renderer_lock);
}

// Sends `path` and `headers` to a renderer, and reads its answer into
// `output` until `deadline` (CLOCK_MONOTONIC milliseconds). 1 when it
// answered, 0 when it could not be asked (it had stopped), -1 when it
// failed or took too long once asked.
static int web_renderer_ask(WebRenderer *renderer, const char *path, const WebText *headers,
                            WebText *output, long long deadline) {
    WebText request = {0};
    web_add_format(&request, "%zu %zu\n", strlen(path), headers->length);
    web_add(&request, path, strlen(path));
    web_add(&request, headers->bytes != NULL ? headers->bytes : "", headers->length);
    size_t done = 0;
    while (done < request.length) {
        ssize_t wrote = write(renderer->to, request.bytes + done, request.length - done);
        if (wrote < 0 && errno == EINTR) {
            continue;
        }
        if (wrote <= 0) {
            free(request.bytes);
            return 0;
        }
        done += (size_t)wrote;
    }
    free(request.bytes);
    // A line with the answer's length, then the answer.
    long long wanted = -1;
    size_t start = 0;
    for (;;) {
        if (wanted < 0) {
            char *line = output->bytes == NULL ? NULL : memchr(output->bytes, '\n', output->length);
            if (line != NULL) {
                wanted = strtoll(output->bytes, NULL, 10);
                start = (size_t)(line - output->bytes) + 1;
            }
        }
        if (wanted >= 0 && output->length >= start + (size_t)wanted) {
            memmove(output->bytes, output->bytes + start, (size_t)wanted);
            output->length = (size_t)wanted;
            return 1;
        }
        struct timespec now;
        clock_gettime(CLOCK_MONOTONIC, &now);
        long long left = deadline - ((long long)now.tv_sec * 1000 + now.tv_nsec / 1000000);
        if (left <= 0) {
            return -1;
        }
#ifdef DESTRIER_WINDOWS
        int ready = web_renderer_readable(renderer->from, (int)left);
#else
        struct pollfd wait = {.fd = renderer->from, .events = POLLIN};
        int ready = poll(&wait, 1, (int)left);
#endif
        if (ready < 0 && errno == EINTR) {
            continue;
        }
        if (ready <= 0) {
            return -1;
        }
        char chunk[16384];
        ssize_t got = read(renderer->from, chunk, sizeof chunk);
        if (got < 0 && errno == EINTR) {
            continue;
        }
        if (got <= 0) {
            // It stopped: a panic while rendering.
            return -1;
        }
        web_add(output, chunk, (size_t)got);
    }
}

// Pages rendered a moment ago, for who asks for the same one in the same
// language (`Server(page_cache = ...)`). Never used for personal pages.
typedef struct WebKeptPage {
    char *key;
    uint64_t hash;
    char *text;
    size_t length;
    int64_t until;
    struct WebKeptPage *next;
} WebKeptPage;

#define WEB_PAGE_BUCKETS 256
#define WEB_PAGE_CACHE_BYTES (64 << 20)
static pthread_mutex_t web_pages_lock = PTHREAD_MUTEX_INITIALIZER;
static WebKeptPage *web_kept_pages[WEB_PAGE_BUCKETS];
static size_t web_kept_bytes = 0;

// A copy of the page kept under `key`, or NULL.
static char *web_page_kept(const char *key, size_t *length) {
    uint64_t hash = web_text_hash(key);
    char *copy = NULL;
    pthread_mutex_lock(&web_pages_lock);
    for (WebKeptPage *page = web_kept_pages[hash % WEB_PAGE_BUCKETS]; page != NULL;
         page = page->next) {
        if (page->hash == hash && strcmp(page->key, key) == 0 && page->until > now()) {
            copy = allocate_bytes(page->length + 1);
            memcpy(copy, page->text, page->length);
            copy[page->length] = '\0';
            *length = page->length;
            break;
        }
    }
    pthread_mutex_unlock(&web_pages_lock);
    return copy;
}

// Keeps a page, and forgets those whose time passed. Once the cache is full of
// pages still in their time, others are not kept.
static void web_page_keep(const char *key, const char *text, size_t length) {
    uint64_t hash = web_text_hash(key);
    int64_t moment = now();
    size_t size = length + strlen(key) + sizeof(WebKeptPage);
    pthread_mutex_lock(&web_pages_lock);
    static int64_t swept = 0;
    bool all = moment - swept > web_page_cache_time;
    for (size_t index = 0; index < WEB_PAGE_BUCKETS; index++) {
        if (!all && index != hash % WEB_PAGE_BUCKETS) {
            continue;
        }
        WebKeptPage **link = &web_kept_pages[index];
        while (*link != NULL) {
            WebKeptPage *page = *link;
            if (page->until <= moment || (page->hash == hash && strcmp(page->key, key) == 0)) {
                *link = page->next;
                web_kept_bytes -= page->length + strlen(page->key) + sizeof(WebKeptPage);
                free(page->key);
                free(page->text);
                free(page);
            } else {
                link = &page->next;
            }
        }
    }
    if (all) {
        swept = moment;
    }
    if (web_kept_bytes + size <= WEB_PAGE_CACHE_BYTES) {
        WebKeptPage *page = allocate_bytes(sizeof(WebKeptPage));
        *page = (WebKeptPage){copy_text(key), hash, web_copy(text, length), length,
                              moment + web_page_cache_time, web_kept_pages[hash % WEB_PAGE_BUCKETS]};
        web_kept_pages[hash % WEB_PAGE_BUCKETS] = page;
        web_kept_bytes += size;
    }
    pthread_mutex_unlock(&web_pages_lock);
}

// Runs the renderer for `path`, as `request` asked for it; its output, or
// NULL when it failed or took too long. The page's fetches to this server
// carry the request's `accept-language` and `language` cookie, which the
// `languages()` middleware reads, so the render comes in the visitor's
// language. Other cookies (a session's) stay out: the render is anonymous,
// unless the server renders personal pages (`Server(personal_pages =
// true)`): then all of them go, and the answer is kept by no cache.
static char *web_render(const char *path, WebRequest *request, size_t *length) {
    const WebEmbedded *renderer = web_embedded("!renderer");
    if (renderer == NULL || web_base[0] == '\0' || !web_renderer_ready(renderer)) {
        return NULL;
    }
    WebText forwarded = {0};
    const char *accept_language = web_header(request, "accept-language");
    if (accept_language != NULL) {
        web_add_format(&forwarded, "accept-language: %s\n", accept_language);
    }
    size_t cookie_length = 0;
    const char *cookie = web_language_cookie(web_header(request, "cookie"), &cookie_length);
    if (web_personal_pages) {
        cookie = web_header(request, "cookie");
        cookie_length = cookie != NULL ? strlen(cookie) : 0;
    }
    if (cookie != NULL) {
        web_add(&forwarded, "cookie: ", 8);
        web_add(&forwarded, cookie, cookie_length);
        web_add(&forwarded, "\n", 1);
    }
    WebText key = {0};
    bool keep = web_page_cache_time > 0 && !web_personal_pages;
    if (keep) {
        web_add_format(&key, "%s\n", path);
        web_add(&key, forwarded.bytes == NULL ? "" : forwarded.bytes, forwarded.length);
        web_add(&key, "", 1);
        char *kept = web_page_kept(key.bytes, length);
        if (kept != NULL) {
            free(key.bytes);
            free(forwarded.bytes);
            return kept;
        }
    }
    struct timespec started;
    clock_gettime(CLOCK_MONOTONIC, &started);
    long long deadline =
        (long long)started.tv_sec * 1000 + started.tv_nsec / 1000000 + WEB_RENDER_MILLISECONDS;
    WebText output = {0};
    int answered = 0;
    // A renderer that stopped while it waited is replaced once.
    for (int attempt = 0; attempt < 2 && answered == 0; attempt++) {
        WebRenderer *running = web_renderer_take();
        if (running == NULL) {
            break;
        }
        output.length = 0;
        answered = web_renderer_ask(running, path, &forwarded, &output, deadline);
        web_renderer_give(running, answered == 1);
    }
    free(forwarded.bytes);
    if (answered != 1) {
        struct timespec now;
        clock_gettime(CLOCK_MONOTONIC, &now);
        long long at = (long long)now.tv_sec * 1000 + now.tv_nsec / 1000000;
        fprintf(stderr, "server: rendering %s failed%s: served as built\n", path,
                at >= deadline ? " (it took too long)" : "");
        free(output.bytes);
        free(key.bytes);
        return NULL;
    }
    if (keep) {
        web_page_keep(key.bytes, output.bytes == NULL ? "" : output.bytes, output.length);
        free(key.bytes);
    }
    if (output.bytes == NULL) {
        output.bytes = calloc(1, 1);
    }
    *length = output.length;
    return output.bytes;
}

static const char *web_status_reason(int status) {
    static const struct {
        int status;
        const char *reason;
    } reasons[] = {
        {200, "OK"}, {201, "Created"}, {202, "Accepted"}, {203, "Non-Authoritative Information"},
        {204, "No Content"}, {205, "Reset Content"}, {206, "Partial Content"},
        {300, "Multiple Choices"}, {301, "Moved Permanently"}, {302, "Found"},
        {303, "See Other"}, {304, "Not Modified"}, {307, "Temporary Redirect"},
        {308, "Permanent Redirect"}, {400, "Bad Request"}, {401, "Unauthorized"},
        {402, "Payment Required"}, {403, "Forbidden"}, {404, "Not Found"},
        {405, "Method Not Allowed"}, {406, "Not Acceptable"}, {408, "Request Timeout"},
        {409, "Conflict"}, {410, "Gone"}, {411, "Length Required"},
        {412, "Precondition Failed"}, {413, "Content Too Large"}, {414, "URI Too Long"},
        {415, "Unsupported Media Type"}, {416, "Range Not Satisfiable"},
        {417, "Expectation Failed"}, {418, "I'm a teapot"}, {421, "Misdirected Request"},
        {422, "Unprocessable Content"}, {423, "Locked"}, {424, "Failed Dependency"},
        {425, "Too Early"}, {426, "Upgrade Required"}, {428, "Precondition Required"},
        {429, "Too Many Requests"}, {431, "Request Header Fields Too Large"},
        {451, "Unavailable For Legal Reasons"}, {500, "Internal Server Error"},
        {501, "Not Implemented"}, {502, "Bad Gateway"}, {503, "Service Unavailable"},
        {504, "Gateway Timeout"}, {505, "HTTP Version Not Supported"},
        {507, "Insufficient Storage"}, {508, "Loop Detected"},
        {511, "Network Authentication Required"},
    };
    for (size_t index = 0; index < sizeof reasons / sizeof reasons[0]; index++) {
        if (reasons[index].status == status) {
            return reasons[index].reason;
        }
    }
    // A code without a name of its own: its class's.
    switch (status / 100) {
    case 2: return "Success";
    case 3: return "Redirection";
    case 4: return "Client Error";
    default: return "Server Error";
    }
}

// Answers a request for a path of the page with its HTML rendered now, with
// `status` unless the rendering set its own (`status(404)`, or a redirect
// after `go`/`replace`). Gives the status sent, or 0, having sent nothing,
// when that cannot be done.
static int web_page(WebConnection *connection, WebRequest *request, bool keep_alive, int status) {
    const WebEmbedded *page = web_embedded("!page");
    const WebEmbedded *title = web_embedded("!title");
    if (page == NULL || title == NULL) {
        return 0;
    }
    WebText wanted = {0};
    web_add(&wanted, request->path, strlen(request->path));
    if (request->query[0] != '\0') {
        web_add(&wanted, "?", 1);
        web_add(&wanted, request->query, strlen(request->query));
    }
    web_add(&wanted, "", 1);
    size_t length = 0;
    char *rendered = connection->head_only ? NULL : web_render(wanted.bytes, request, &length);
    free(wanted.bytes);
    if (rendered == NULL && !connection->head_only) {
        return 0;
    }
    // A line with the number of the head's lines, the status the page set
    // (0 for none), its `<html lang>` and where it redirects (empty for
    // nowhere); the head, then the view.
    const char *text = rendered != NULL ? rendered : "0\n";
    size_t text_length = rendered != NULL ? length : 2;
    const char *end = text + text_length;
    char *after = NULL;
    long lines = strtol(text, &after, 10);
    const char *head = memchr(text, '\n', text_length);
    head = head == NULL ? end : head + 1;
    long set = after < head && *after == ' ' ? strtol(after + 1, &after, 10) : 0;
    if (set >= 200 && set <= 599) {
        status = (int)set;
    }
    // The `<html lang>` (escaped by the page), up to the next space.
    const char *language = "en";
    size_t language_length = 2;
    if (after < head - 1 && *after == ' ') {
        const char *from = after + 1;
        const char *to = from;
        while (to < head - 1 && *to != ' ' && (unsigned char)*to >= 0x20 && *to != 0x7f) {
            to++;
        }
        if (to > from) {
            language = from;
            language_length = (size_t)(to - from);
        }
        after = (char *)to;
    }
    WebText location = {0};
    if (status >= 300 && status < 400 && after < head - 1 && *after == ' ') {
        // Up to a control character: nothing may end the header early.
        const char *from = after + 1;
        const char *to = from;
        while (to < head - 1 && (unsigned char)*to >= 0x20 && *to != 0x7f) {
            to++;
        }
        web_add(&location, from, (size_t)(to - from));
    }
    if (status >= 300 && status < 400 && location.length == 0) {
        // A redirect needs somewhere to go.
        status = 200;
    }
    const char *view = head;
    for (long line = 0; line < lines && view < end; line++) {
        const char *next = memchr(view, '\n', (size_t)(end - view));
        view = next == NULL ? end : next + 1;
    }
    size_t head_length = (size_t)(view - head);
    size_t view_length = (size_t)(end - view);
    // A head without a title gets the page's.
    bool titled = memmem(head, head_length, "<title>", 7) != NULL;
    WebText body = {0};
    for (size_t at = 0; at < page->length; at++) {
        unsigned char byte = page->bytes[at];
        if (byte == 1) {
            if (!titled) {
                web_add(&body, (const char *)title->bytes, title->length);
                web_add(&body, "\n    ", 5);
            }
            web_add(&body, head, head_length);
        } else if (byte == 2) {
            web_add(&body, view, view_length);
        } else if (byte == 3) {
            web_add(&body, language, language_length);
        } else {
            web_add(&body, (const char *)&page->bytes[at], 1);
        }
    }
    free(rendered);
    WebText reply = {0};
    web_add_format(&reply,
                   "HTTP/1.1 %d %s\r\ncontent-type: text/html; charset=utf-8\r\n"
                   "content-length: %lld\r\ncache-control: %s\r\n",
                   status, web_status_reason(status), (long long)body.length,
                   web_personal_pages ? "private, no-store" : "no-cache");
    if (location.length > 0) {
        web_add(&reply, "location: ", 10);
        web_add(&reply, location.bytes, location.length);
        web_add(&reply, "\r\n", 2);
    }
    free(location.bytes);
    // The render follows the visitor's language (see web_render).
    if (web_vary_accept) {
        web_add(&reply, "vary: accept, accept-language, cookie\r\n", 39);
    } else {
        web_add(&reply, "vary: accept-language, cookie\r\n", 31);
    }
    web_add_common_headers(&reply, keep_alive);
    web_add(&reply, "\r\n", 2);
    bool sent = web_send_text(connection, &reply);
    free(reply.bytes);
    if (connection->holding != NULL) {
        connection->holding->owned = body.bytes;
        connection->holding->bytes = body.bytes;
        connection->holding->length = (long long)body.length;
        return status;
    }
    if (sent && !connection->head_only) {
        web_send(connection, body.bytes, body.length);
    }
    free(body.bytes);
    return status;
}

// The tag of a file kept in the program: a hash of what it holds.
static uint64_t web_embedded_tag(const WebEmbedded *embedded) {
    // (Worked out once for each file; two threads doing it at once write the
    // same.)
    static _Atomic(uint64_t) tags[64];
    size_t number = (size_t)(embedded - destrier_frontend_files);
    uint64_t hash = number < 64 ? atomic_load(&tags[number]) : 0;
    if (hash == 0) {
        hash = 1469598103934665603u;
        size_t at = 0;
        for (; at + 8 <= embedded->length; at += 8) {
            uint64_t bits;
            memcpy(&bits, embedded->bytes + at, sizeof bits);
            hash = (hash ^ bits) * 0x9e3779b97f4a7c15u;
            hash ^= hash >> 32;
        }
        for (; at < embedded->length; at++) {
            hash = (hash ^ embedded->bytes[at]) * 1099511628211u;
        }
        hash |= 1;
        if (number < 64) {
            atomic_store(&tags[number], hash);
        }
    }
    return hash;
}

// Sends a file kept in the program, compressed when the client takes it, or
// a 304 when the client has it. Gives the status sent.
static int web_send_embedded(WebConnection *connection, WebRequest *request,
                             const WebEmbedded *embedded, const char *media, int status,
                             bool keep_alive) {
    char packed_path[1100];
    snprintf(packed_path, sizeof packed_path, "!gzip%s", embedded->path);
    const WebEmbedded *packed = web_embedded(packed_path);
    WebFile file = {
        .media = media,
        .status = status,
        .length = (long long)embedded->length,
        .packed = packed != NULL && web_accepts_gzip(request),
        .varies = packed != NULL,
    };
    snprintf(file.tag, sizeof file.tag, "%016llx",
             (unsigned long long)web_embedded_tag(embedded));
    if (file.packed) {
        embedded = packed;
        file.length = (long long)packed->length;
    }
    bool sent = web_send_file_head(connection, request, &file, keep_alive);
    if (connection->holding != NULL) {
        connection->holding->bytes = (const char *)embedded->bytes;
        connection->holding->length = file.length;
    } else if (sent && file.status != 304 && !connection->head_only) {
        web_send(connection, (const char *)embedded->bytes, embedded->length);
    }
    return file.status;
}

static bool web_path_fits(const char *pattern, const char *path);

// Whether a client sending this `Accept` header takes HTML: 2 when it
// names `text/html`, 1 when it takes it without naming it (no header,
// `*/*`, `text/*`), 0 when it does not (other types only, or `q=0`). The
// most exact range that fits decides, as HTTP says; names in any case.
static int web_accepts_html(const char *accept) {
    if (accept == NULL) {
        return 1;
    }
    // How exact the best range seen is (3 `text/html`, 2 `text/*`, 1
    // `*/*`), and whether it has a `q` above 0.
    int exact = 0;
    bool wanted = false;
    const char *at = accept;
    while (*at != '\0') {
        while (*at == ' ' || *at == '\t' || *at == ',') {
            at++;
        }
        const char *end = at;
        while (*end != '\0' && *end != ',') {
            end++;
        }
        const char *name_end = at;
        while (name_end < end && *name_end != ';' && *name_end != ' ' && *name_end != '\t') {
            name_end++;
        }
        size_t length = (size_t)(name_end - at);
        int fits = 0;
        if (length == 9 && strncasecmp(at, "text/html", 9) == 0) {
            fits = 3;
        } else if (length == 6 && strncasecmp(at, "text/*", 6) == 0) {
            fits = 2;
        } else if (length == 3 && memcmp(at, "*/*", 3) == 0) {
            fits = 1;
        }
        if (fits > exact) {
            // Its `q` (1 when it has none): zero refuses the type.
            bool positive = true;
            for (const char *part = name_end; part < end; part++) {
                if (*part != ';') {
                    continue;
                }
                const char *value = part + 1;
                while (value < end && (*value == ' ' || *value == '\t')) {
                    value++;
                }
                if (end - value >= 2 && (value[0] == 'q' || value[0] == 'Q') && value[1] == '=') {
                    positive = false;
                    for (const char *digit = value + 2; digit < end && *digit != ';'; digit++) {
                        if (*digit >= '1' && *digit <= '9') {
                            positive = true;
                        }
                    }
                    break;
                }
            }
            exact = fits;
            wanted = positive;
        }
        at = end;
    }
    if (!wanted) {
        return 0;
    }
    return exact == 3 ? 2 : 1;
}


// For a page with routes (`@app.route(path)`), the page itself answers a
// browser's GET that no route of the server answered: with 200 at the
// paths of its routes (a deep link: `/blog/hello`), else with 404, its
// view for URLs no route matches showing. Rendered for the request when
// the page's renderer works. Gives the status sent, or 0 when the page
// does not answer.
static int web_page_route(WebConnection *connection, WebRequest *request, bool keep_alive) {
    if (strcmp(request->method, "GET") != 0 && strcmp(request->method, "HEAD") != 0) {
        return 0;
    }
    int taken = web_accepts_html(web_header(request, "accept"));
    if (taken == 0) {
        return 0;
    }
    const WebEmbedded *routes = web_embedded("!routes");
    const WebEmbedded *page = web_embedded("/index.html");
    if (routes == NULL || page == NULL) {
        return 0;
    }
    // The path without a final `/`, as the page reads it.
    size_t length = strlen(request->path);
    char *path = malloc(length + 1);
    memcpy(path, request->path, length + 1);
    while (length > 1 && path[length - 1] == '/') {
        path[--length] = '\0';
    }
    int status = 404;
    const char *at = (const char *)routes->bytes;
    const char *end = at + routes->length;
    while (at < end && status == 404) {
        const char *line_end = memchr(at, '\n', (size_t)(end - at));
        if (line_end == NULL) {
            line_end = end;
        }
        char pattern[1024];
        size_t pattern_length = (size_t)(line_end - at);
        if (pattern_length < sizeof pattern) {
            memcpy(pattern, at, pattern_length);
            // Without a final `/` too: `/blog/{slug}/` is the page's
            // `/blog/hello` and `/blog/hello/`.
            while (pattern_length > 1 && pattern[pattern_length - 1] == '/') {
                pattern_length--;
            }
            pattern[pattern_length] = '\0';
            if (web_path_fits(pattern, path)) {
                status = 200;
            }
        }
        at = line_end + 1;
    }
    free(path);
    // A path of no route of the page: its "not found" view only for a
    // client that asks for HTML by name (a `fetch` to a mistyped API path
    // gets the server's JSON 404, not a page).
    if (status == 404 && taken < 2) {
        return 0;
    }
    web_vary_accept = true;
    int sent = web_page(connection, request, keep_alive, status);
    if (sent == 0) {
        sent = web_send_embedded(connection, request, page, "text/html; charset=utf-8", status,
                                 keep_alive);
    }
    web_vary_accept = false;
    return sent;
}

#endif

#ifdef DESTRIER_FRONTEND
// A file of the frontend built from `Server(frontend = ...)` at the
// request's path: its pages (`/`, or one of its `paths`) when `pages`, else
// its other files (script, WebAssembly, styles). Gives the status sent, or
// 0. Pages are served only after the app's own routes did not answer, so
// that a route at `/` comes first.
static int web_frontend_file(WebConnection *connection, WebRequest *request, bool keep_alive,
                             bool pages) {
    if (strcmp(request->method, "GET") != 0 && strcmp(request->method, "HEAD") != 0) {
        return 0;
    }
    // The page built from `Server(frontend = ...)`, kept in the program. A
    // path of the page (`/`, or one of its `paths`) is rendered for each
    // request when the page's renderer works, or else served as rendered
    // when the program was built.
    char wanted[1024];
    if (strcmp(request->path, "/") == 0) {
        snprintf(wanted, sizeof wanted, "/index.html");
    } else {
        snprintf(wanted, sizeof wanted, "%s", request->path);
        size_t length = strlen(wanted);
        while (length > 1 && wanted[length - 1] == '/') {
            wanted[--length] = '\0';
        }
        // A folder's page: `/admin` is `/admin/index.html`.
        if (web_embedded(wanted) == NULL && length + 12 < sizeof wanted) {
            char folder[1024];
            snprintf(folder, sizeof folder, "%s/index.html", wanted);
            if (web_embedded(folder) != NULL) {
                snprintf(wanted, sizeof wanted, "%s", folder);
            }
        }
    }
    for (size_t index = 0; index < destrier_frontend_count; index++) {
        const WebEmbedded *embedded = &destrier_frontend_files[index];
        if (strcmp(wanted, embedded->path) != 0) {
            continue;
        }
        const char *slash = strrchr(embedded->path, '/');
        bool page = strcmp(embedded->path, "/index.html") == 0 || strchr(slash, '.') == NULL;
        if (page != pages) {
            return 0;
        }
        int rendered = page ? web_page(connection, request, keep_alive, 200) : 0;
        if (rendered != 0) {
            return rendered;
        }
        return web_send_embedded(connection, request, embedded,
                                 page ? "text/html; charset=utf-8" : web_media_type(embedded->path),
                                 200, keep_alive);
    }
    return 0;
}
#endif

// Sends `length` bytes of an open file, from where it stands. A file that got
// shorter ends the connection: its head promised more.
static void web_send_open_file(WebConnection *connection, int descriptor, long long length) {
#ifdef __linux__
    // From the file to the socket without coming through here.
    while (connection->tls == NULL && !connection->failed && length > 0) {
        size_t most = length > (1 << 30) ? (size_t)1 << 30 : (size_t)length;
        ssize_t sent = sendfile(connection->socket, descriptor, NULL, most);
        if (sent < 0 && errno == EINTR) {
            continue;
        }
        if (sent < 0 && (errno == EINVAL || errno == ENOSYS)) {
            break;  // not from this kind of file
        }
        if (sent <= 0) {
            connection->failed = true;
            return;
        }
        length -= sent;
    }
#endif
    char chunk[65536];
    while (length > 0 && !connection->failed) {
        size_t most = length > (long long)sizeof chunk ? sizeof chunk : (size_t)length;
        ssize_t got = read(descriptor, chunk, most);
        if (got < 0 && errno == EINTR) {
            continue;
        }
        if (got <= 0) {
            connection->failed = true;
            return;
        }
        web_send(connection, chunk, (size_t)got);
        length -= got;
    }
}

// Whether `path` is in `folder` once their links are followed: a link out of
// a served folder serves nothing.
static bool web_inside(const char *folder, const char *path) {
#ifdef DESTRIER_WINDOWS
    (void)folder;
    (void)path;
    return true;
#else
    char *root = realpath(folder, NULL);
    char *real = realpath(path, NULL);
    bool inside = false;
    if (root != NULL && real != NULL) {
        size_t length = strlen(root);
        while (length > 0 && root[length - 1] == '/') {
            length--;
        }
        inside = strncmp(real, root, length) == 0 && real[length] == '/';
    }
    free(root);
    free(real);
    return inside;
#endif
}

// What a request's `range` asks of a file (RFC 9110): one range of bytes,
// which sets `from` and `length`. 206 then, 416 when the file has none of it,
// and 200 for the whole file: without the header, for several ranges, or
// when `if-range` names another version of the file.
static int web_range(WebRequest *request, const WebFile *file, long long *from,
                     long long *length) {
    const char *range = web_header(request, "range");
    if (range == NULL || strncasecmp(range, "bytes=", 6) != 0 || strchr(range, ',') != NULL) {
        return 200;
    }
    const char *version = web_header(request, "if-range");
    if (version != NULL) {
        size_t tag_length = strlen(file->tag);
        bool same = version[0] == '"' ? strncmp(version + 1, file->tag, tag_length) == 0 &&
                                            strcmp(version + 1 + tag_length, "\"") == 0
                                      : strcmp(version, file->modified) == 0;
        if (!same) {
            return 200;
        }
    }
    const char *at = range + 6;
    size_t first_digits = strspn(at, "0123456789");
    const char *dash = at + first_digits;
    size_t last_digits = *dash == '-' ? strspn(dash + 1, "0123456789") : 0;
    if (*dash != '-' || dash[1 + last_digits] != '\0' || first_digits + last_digits == 0 ||
        first_digits > 18 || last_digits > 18) {
        return 200;
    }
    long long size = file->length;
    long long first = first_digits > 0 ? strtoll(at, NULL, 10) : 0;
    long long last = last_digits > 0 ? strtoll(dash + 1, NULL, 10) : size - 1;
    if (first_digits == 0) {
        // The last bytes of the file.
        if (last == 0) {
            return 416;
        }
        first = last < size ? size - last : 0;
        last = size - 1;
    } else if (last_digits > 0 && last < first) {
        return 200;
    }
    if (first >= size) {
        return 416;
    }
    if (last >= size) {
        last = size - 1;
    }
    *from = first;
    *length = last - first + 1;
    return 206;
}

// Serves a file from a folder given in `files`, when the path is under one
// and the file exists. Otherwise the app answers.
static bool web_static(WebConnection *connection, WebRequest *request, bool keep_alive,
                       int *status) {
    if (strcmp(request->method, "GET") != 0 && strcmp(request->method, "HEAD") != 0) {
        return false;
    }
#ifdef DESTRIER_FRONTEND
    int file_status = web_frontend_file(connection, request, keep_alive, false);
    if (file_status != 0) {
        *status = file_status;
        return true;
    }
#endif
    const char *path = request->path;
    size_t best = (size_t)-1;
    size_t best_length = 0;
    for (size_t index = 0; index + 1 < web_mounts.count; index += 2) {
        const char *prefix = web_mounts.items[index];
        size_t length = strlen(prefix);
        while (length > 0 && prefix[length - 1] == '/') {
            length--;
        }
        if (strncmp(path, prefix, length) == 0 && (path[length] == '/' || path[length] == '\0') &&
            (best == (size_t)-1 || length >= best_length)) {
            best = index;
            best_length = length;
        }
    }
    if (best == (size_t)-1) {
        return false;
    }
    const char *rest = path + best_length;
    // No way out of the folder.
    for (const char *at = rest; *at != '\0';) {
        while (*at == '/') {
            at++;
        }
        const char *end = strchr(at, '/');
        size_t length = end == NULL ? strlen(at) : (size_t)(end - at);
        // Nor hidden files (`.env`, `.git`), but for the folder where the
        // web keeps what others look for (RFC 8615).
        bool hidden = length > 0 && at[0] == '.' &&
                      !(length == 11 && strncmp(at, ".well-known", 11) == 0);
        if (hidden || memchr(at, '\\', length) != NULL) {
            return false;
        }
        at += length;
    }
    WebText file = {0};
    web_add_c(&file, web_mounts.items[best + 1]);
    web_add_c(&file, "/");
    web_add_c(&file, rest);
    struct stat information;
    if (stat(file.bytes, &information) == 0 && S_ISDIR(information.st_mode)) {
        web_add_c(&file, "/index.html");
    }
    int descriptor = open(file.bytes, O_RDONLY | O_CLOEXEC);
    if (descriptor < 0 || fstat(descriptor, &information) != 0 ||
        !S_ISREG(information.st_mode)) {
        if (descriptor >= 0) {
            close(descriptor);
        }
        free(file.bytes);
        return false;
    }
    if (!web_inside(web_mounts.items[best + 1], file.bytes)) {
        close(descriptor);
        free(file.bytes);
        return false;
    }
    WebFile sending = {
        .media = web_media_type(file.bytes),
        .status = 200,
        .length = (long long)information.st_size,
        // An SVG picture (an upload `only` allowed, say) runs no script.
        .picture = strcmp(web_media_type(file.bytes), "image/svg+xml") == 0,
        .guarded = true,
    };
    snprintf(sending.tag, sizeof sending.tag, "%llx-%llx%09lx",
             (unsigned long long)information.st_size, (unsigned long long)information.st_mtime,
             web_modified_nanoseconds(&information));
    struct tm parts;
    gmtime_r(&information.st_mtime, &parts);
    strftime(sending.modified, sizeof sending.modified, "%a, %d %b %Y %H:%M:%S GMT", &parts);
    // The same file compressed, beside it (`dst build` writes them for a
    // page), unless the file changed since.
    struct stat packed_information;
    web_add_c(&file, ".gz");
    int packed = open(file.bytes, O_RDONLY | O_CLOEXEC);
    if (packed >= 0 && fstat(packed, &packed_information) == 0 &&
        S_ISREG(packed_information.st_mode) &&
        packed_information.st_mtime >= information.st_mtime) {
        sending.varies = true;
        if (web_accepts_gzip(request) && web_header(request, "range") == NULL) {
            sending.packed = true;
            sending.length = (long long)packed_information.st_size;
            int plain = descriptor;
            descriptor = packed;
            packed = plain;
        }
    }
    if (packed >= 0) {
        close(packed);
    }
    long long from = 0;
    sending.whole = sending.length;
    sending.ranges = true;
    sending.status = web_range(request, &sending, &from, &sending.length);
    sending.from = from;
    if (sending.status == 416) {
        sending.length = 0;
    } else if (sending.status == 206 && lseek(descriptor, (off_t)from, SEEK_SET) < 0) {
        sending.status = 200;
        sending.length = sending.whole;
    }
    bool sent = web_send_file_head(connection, request, &sending, keep_alive) &&
                sending.status != 304 && sending.status != 416;
    free(file.bytes);
    if (connection->holding != NULL) {
        connection->holding->descriptor = descriptor;
        connection->holding->length = sending.length;
        *status = sending.status;
        return true;
    }
    if (sent && !connection->head_only) {
        web_send_open_file(connection, descriptor, sending.length);
    }
    close(descriptor);
    *status = sending.status;
    return true;
}

// ----- Streamed answers -----------------------------------------------------------------

// Called by `server.stream`: the first call sends the head (fields: the
// status and the media type), each later one a piece of the body. False
// once the client is gone.
bool destrier_server_stream(int64_t connection_word, String *text) {
    (void)connection_word;
    WebConnection *connection = web_current;
    if (connection == NULL || connection->failed) {
        return false;
    }
    if (!connection->stream_started) {
        connection->stream_started = true;
        WebFields head = web_fields(text->bytes, (size_t)text->length);
        WebText out = {0};
        int status = atoi(web_field_at(&head, 0));
        if (status < 100 || status > 999) {
            status = 200;
        }
        const char *reason = web_field_at(&head, 2);
        web_add_format(&out, "HTTP/1.1 %d %s\r\n", status, reason[0] != '\0' ? reason : "OK");
        const char *media = web_field_at(&head, 1);
        web_add_header(&out, "content-type", 12, media, strlen(media));
        if (!connection->http10) {
            web_add_c(&out, "transfer-encoding: chunked\r\n");
        }
        web_add_c(&out, "cache-control: no-cache\r\n");
        web_add_common_headers(&out, !connection->http10);
        web_add(&out, "\r\n", 2);
        bool sent = web_send_text(connection, &out);
        free(out.bytes);
        web_fields_free(&head);
        return sent;
    }
    if (text->length == 0 || connection->head_only) {
        return true;
    }
    if (connection->http10) {
        return web_send(connection, text->bytes, (size_t)text->length);
    }
    WebText out = {0};
    web_add_format(&out, "%zx\r\n", (size_t)text->length);
    web_add(&out, text->bytes, (size_t)text->length);
    web_add(&out, "\r\n", 2);
    bool sent = web_send_text(connection, &out);
    free(out.bytes);
    return sent;
}

// ----- Websockets -----------------------------------------------------------------------

static bool web_send_frame(WebConnection *connection, int opcode, const char *bytes,
                           size_t length) {
    WebText frame = {0};
    unsigned char head[10];
    size_t head_length = 2;
    head[0] = (unsigned char)(0x80 | opcode);
    if (length < 126) {
        head[1] = (unsigned char)length;
    } else if (length < 65536) {
        head[1] = 126;
        head[2] = (unsigned char)(length >> 8);
        head[3] = (unsigned char)length;
        head_length = 4;
    } else {
        head[1] = 127;
        for (int index = 0; index < 8; index++) {
            head[2 + index] = (unsigned char)((uint64_t)length >> (56 - 8 * index));
        }
        head_length = 10;
    }
    web_add(&frame, (const char *)head, head_length);
    if (length > 0) {
        web_add(&frame, bytes, length);
    }
    bool sent = web_send_text(connection, &frame);
    free(frame.bytes);
    return sent;
}

static void web_send_close(WebConnection *connection, int code) {
    char payload[2] = {(char)(code >> 8), (char)(code & 0xFF)};
    web_send_frame(connection, 8, payload, 2);
}

// Reads one frame from the buffer: gives its opcode (and sets `payload`,
// which the caller frees, `length` and `final`), -1 when the client broke
// the protocol, -2 when the frame is too large, -3 when the buffer does not
// hold all of it yet.
static int web_parse_frame(WebConnection *connection, char **payload, size_t *length,
                           bool *final);

static int web_read_frame(WebConnection *connection, char **payload, size_t *length,
                          bool *final) {
    size_t start = connection->start;
    connection->incomplete = false;
    int opcode = web_parse_frame(connection, payload, length, final);
    if (opcode == -1 && connection->incomplete) {
        connection->start = start;
        return -3;
    }
    return opcode;
}

static int web_parse_frame(WebConnection *connection, char **payload, size_t *length,
                           bool *final) {
    if (!web_need(connection, 2)) {
        return -1;
    }
    unsigned char *bytes = (unsigned char *)connection->buffer + connection->start;
    *final = (bytes[0] & 0x80) != 0;
    int opcode = bytes[0] & 0x0F;
    bool masked = (bytes[1] & 0x80) != 0;
    uint64_t size = bytes[1] & 0x7F;
    size_t head = 2;
    if (size == 126) {
        if (!web_need(connection, 4)) {
            return -1;
        }
        bytes = (unsigned char *)connection->buffer + connection->start;
        size = ((uint64_t)bytes[2] << 8) | bytes[3];
        head = 4;
    } else if (size == 127) {
        if (!web_need(connection, 10)) {
            return -1;
        }
        bytes = (unsigned char *)connection->buffer + connection->start;
        size = 0;
        for (int index = 0; index < 8; index++) {
            size = (size << 8) | bytes[2 + index];
        }
        head = 10;
    }
    if (!masked) {
        return -1;  // clients must mask what they send
    }
    if (opcode >= 8 && (size > 125 || !*final)) {
        return -1;  // pings, pongs and closes are short and whole
    }
    if (size > WEB_MESSAGE_LIMIT) {
        return -2;
    }
    if (!web_need(connection, head + 4 + (size_t)size)) {
        return -1;
    }
    bytes = (unsigned char *)connection->buffer + connection->start;
    unsigned char *mask = bytes + head;
    char *out = allocate_bytes((size_t)size + 1);
    for (size_t index = 0; index < size; index++) {
        out[index] = (char)(bytes[head + 4 + index] ^ mask[index % 4]);
    }
    out[size] = '\0';
    connection->start += head + 4 + (size_t)size;
    *payload = out;
    *length = (size_t)size;
    return opcode;
}

// Gives an event to the socket's handler and does what its reply says.
// False when the connection should close.
// Calls the socket's handler with an event; for "open", `request` is the
// upgrade request as `web_request_text` writes it. NULL when it panicked.
static String *web_socket_call(WebConnection *connection, size_t index, const char *kind,
                               const char *state, const char *text, size_t text_length,
                               const char *topic, const WebText *request) {
    WebText event = {0};
    web_field_c(&event, "socket");
    char number[32];
    snprintf(number, sizeof number, "%" PRId64, connection->id);
    web_field_c(&event, number);
    snprintf(number, sizeof number, "%zu", index);
    web_field_c(&event, number);
    web_field_c(&event, kind);
    web_field_c(&event, state);
    web_field(&event, text, text_length);
    web_field_c(&event, topic);
    if (request != NULL) {
        web_field(&event, request->bytes, request->length);
    } else {
        web_field(&event, "", 0);
    }
    String *reply = web_call(&event);
    free(event.bytes);
    return reply;
}

// Does what a handler's reply to an event says. False when the connection
// should close.
static bool web_socket_apply(WebConnection *connection, const char *kind, char **state,
                             String *reply);

// Gives an event to the socket's handler and does what its reply says.
// False when the connection should close.
static bool web_socket_event(WebConnection *connection, size_t index, const char *kind,
                             char **state, const char *text, size_t text_length,
                             const char *topic) {
    String *reply =
        web_socket_call(connection, index, kind, *state, text, text_length, topic, NULL);
    if (reply == NULL) {
        web_send_close(connection, 1011);
        return false;
    }
    return web_socket_apply(connection, kind, state, reply);
}

static bool web_socket_apply(WebConnection *connection, const char *kind, char **state,
                             String *reply) {
    WebFields step = web_fields(reply->bytes, (size_t)reply->length);
    destrier_release(reply);
    free(*state);
    *state = copy_text(web_field_at(&step, 0));
    bool close_now = web_field_at(&step, 1)[0] != '\0';
    bool open = strcmp(kind, "close") != 0;
    const char *lists[4];
    for (int list = 0; list < 4; list++) {
        lists[list] = web_field_at(&step, 2 + (size_t)list);
    }
    // Topics are joined and left before anything is sent: a client that
    // reads what the reply sends (a welcome) is in its topics by then, so a
    // publish made after that reaches it.
    WebFields joins = web_fields(lists[1], strlen(lists[1]));
    for (size_t item = 0; item < joins.count && strcmp(kind, "close") != 0; item++) {
        web_join(connection, joins.items[item]);
    }
    web_fields_free(&joins);
    WebFields leaves = web_fields(lists[2], strlen(lists[2]));
    for (size_t item = 0; item < leaves.count; item++) {
        web_leave(connection, leaves.items[item]);
    }
    web_fields_free(&leaves);
    WebFields sends = web_fields(lists[0], strlen(lists[0]));
    for (size_t item = 0; item < sends.count && open; item++) {
        open = web_send_frame(connection, 1, sends.items[item], sends.lengths[item]);
    }
    web_fields_free(&sends);
    WebFields publishes = web_fields(lists[3], strlen(lists[3]));
    for (size_t item = 0; item + 1 < publishes.count; item += 2) {
        web_deliver(publishes.items[item], publishes.items[item + 1]);
    }
    web_fields_free(&publishes);
    web_fields_free(&step);
    if (close_now && open) {
        web_send_close(connection, 1000);
    }
    return open && !close_now;
}

// Whether a path fits a websocket's: the same parts, where a `{name}` part
// takes any part that is not empty.
static bool web_path_fits(const char *pattern, const char *path) {
    while (*pattern != '\0' && *path != '\0') {
        if (*pattern == '{') {
            const char *close = strchr(pattern, '}');
            if (close == NULL || *path == '/') {
                return false;
            }
            // `{name...}`, last: the rest of the path, slashes and all.
            if (close - pattern >= 4 && strncmp(close - 3, "...", 3) == 0 && close[1] == '\0') {
                return true;
            }
            pattern = close + 1;
            while (*path != '\0' && *path != '/') {
                path++;
            }
            continue;
        }
        if (*pattern != *path) {
            return false;
        }
        pattern++;
        path++;
    }
    return *pattern == '\0' && *path == '\0';
}

static bool web_wants_socket(WebRequest *request) {
    return strcmp(request->method, "GET") == 0 &&
           web_has_token(web_header(request, "upgrade"), "websocket") &&
           web_header(request, "sec-websocket-key") != NULL;
}

// Answers a websocket's upgrade request and gives `on_open` the request.
// False when the connection should close (refused, or `on_open` closed it).
static bool web_socket_open(WebConnection *connection, WebRequest *request, size_t index) {
    const char *version = web_header(request, "sec-websocket-version");
    if (version == NULL || strcmp(version, "13") != 0) {
        static const char refusal[] =
            "HTTP/1.1 426 Upgrade Required\r\nsec-websocket-version: 13\r\ncontent-length: "
            "0\r\nconnection: close\r\n\r\n";
        web_send(connection, refusal, sizeof refusal - 1);
        return false;
    }
    WebText key = {0};
    web_add_c(&key, web_header(request, "sec-websocket-key"));
    web_add_c(&key, "258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    unsigned char digest[20];
    destrier_sha1((const unsigned char *)key.bytes, key.length, digest);
    free(key.bytes);
    char accept[64];
    destrier_base64(digest, sizeof digest, accept, sizeof accept);
    // `on_open` reads the request first, and may refuse it with an answer.
    WebText upgrade = {0};
    web_request_text(connection, request, &upgrade);
    web_turn_begin();
    String *opened = web_socket_call(connection, index, "open", "", "", 0, "", &upgrade);
    web_turn_end();
    free(upgrade.bytes);
    if (opened == NULL) {
        web_refuse(connection, 500, "Internal Server Error");
        return false;
    }
    {
        WebFields step = web_fields(opened->bytes, (size_t)opened->length);
        const char *refusal = web_field_at(&step, 6);
        if (refusal[0] != '\0') {
            String *answer = destrier_string_new(refusal, (int64_t)strlen(refusal));
            web_send_response(connection, answer, false);
            destrier_release(answer);
            web_fields_free(&step);
            destrier_release(opened);
            return false;
        }
        web_fields_free(&step);
    }
    WebText head = {0};
    web_add_format(&head,
                   "HTTP/1.1 101 Switching Protocols\r\nupgrade: websocket\r\nconnection: "
                   "Upgrade\r\nsec-websocket-accept: %s\r\nserver: destrier\r\n\r\n",
                   accept);
    bool open = web_send_text(connection, &head);
    free(head.bytes);
    if (!open) {
        destrier_release(opened);
        return false;
    }
    connection->websocket = true;
    connection->socket_index = index;
    connection->socket_state = copy_text("");
    // From here, `close` runs when the connection ends (see `web_end`).
    return web_socket_apply(connection, "open", &connection->socket_state, opened);
}

// Gives the topic messages waiting to the handler. False when the
// connection should close.
static bool web_socket_topics(WebConnection *connection) {
    pthread_mutex_lock(&connection->lock);
    WebMessage *messages = connection->messages;
    connection->messages = connection->last_message = NULL;
    connection->message_bytes = 0;
    bool open = !connection->flooded;
    pthread_mutex_unlock(&connection->lock);
    while (messages != NULL) {
        WebMessage *next = messages->next;
        if (open) {
            open = web_socket_event(connection, connection->socket_index, "topic",
                                    &connection->socket_state, messages->text,
                                    strlen(messages->text), messages->topic);
        }
        free(messages->topic);
        free(messages->text);
        free(messages);
        messages = next;
    }
    return open;
}

// Answers the frames buffered. False when the connection should close.
static bool web_socket_frames(WebConnection *connection) {
    size_t index = connection->socket_index;
    WebText *message = &connection->socket_message;
    for (;;) {
        char *payload = NULL;
        size_t length = 0;
        bool final = false;
        int opcode = web_read_frame(connection, &payload, &length, &final);
        if (opcode == -3) {
            return true;
        }
        if (opcode == -2) {
            web_send_close(connection, 1009);
            return false;
        }
        if (opcode < 0) {
            return false;
        }
        bool open = true;
        if (opcode == 8) {
            if (length >= 2) {
                web_send_frame(connection, 8, payload, 2);
            } else {
                web_send_frame(connection, 8, "", 0);
            }
            open = false;
        } else if (opcode == 9) {
            open = web_send_frame(connection, 10, payload, length);
        } else if (opcode == 10) {
            // A pong: nothing to do.
        } else if (opcode == 0 || opcode == 1 || opcode == 2) {
            if ((opcode == 0) != connection->in_message ||
                message->length + length > WEB_MESSAGE_LIMIT) {
                web_send_close(connection, 1002);
                open = false;
            } else {
                web_add(message, payload, length);
                connection->in_message = !final;
                if (final) {
                    open = web_socket_event(connection, index, "message",
                                            &connection->socket_state,
                                            message->bytes == NULL ? "" : message->bytes,
                                            message->length, "");
                    message->length = 0;
                }
            }
        } else {
            web_send_close(connection, 1002);
            open = false;
        }
        free(payload);
        if (!open || connection->failed) {
            return false;
        }
    }
}

// Does what a websocket's server thread was given it for. False when the
// connection should close.
static bool web_socket_serve(WebConnection *connection, unsigned wanted) {
    if (wanted & WEB_WANT_STOP) {
        web_send_close(connection, 1001);
        return false;
    }
    bool open = true;
    if (wanted & WEB_WANT_TOPIC) {
        open = web_socket_topics(connection);
    }
    if (open && (wanted & WEB_WANT_READ)) {
        connection->pinged = false;
        web_take(connection);
        open = web_socket_frames(connection);
        if (open && (connection->ended || connection->failed)) {
            open = false;
        }
    }
    int64_t moment = now();
    if (open && (wanted & WEB_WANT_TIME) && moment >= connection->deadline) {
        // Keeps proxies from closing a quiet connection, and finds the
        // clients that are gone: they do not answer.
        open = !connection->pinged && web_send_frame(connection, 9, "", 0);
        connection->pinged = true;
    }
    if (wanted & (WEB_WANT_READ | WEB_WANT_TIME)) {
        connection->deadline = moment + (int64_t)WEB_PING_MILLISECONDS * 1000000;
    }
    return open;
}

// ----- Requests as Destrier values ------------------------------------------------------
//
// An HTTP request is not written as fields: the program's `request`
// function is given the request's `WebCall` (as an Int), reads each part
// as a Destrier value (`server_request_*`) and gives its response back the
// same way (`server_reply`), so neither side writes or parses text.

typedef struct WebCall {
    WebConnection *connection;
    WebRequest *request;
    // A multipart form, and once it was asked for, its parts as fields (see
    // `web_multipart`).
    bool multipart;
    bool parsed;
    WebText parts;
    // The query's names and values, decoded (and cleaned like fields),
    // alternating.
    String **query;
    size_t query_count;
    // The response, once `server_reply` gave it.
    bool replied;
    int64_t status;
    String *reason;
    Map *headers;
    String *body;
    // The file the app was told of, sent if its response still is the file's.
    bool found;
    WebFound held;
} WebCall;

static WebCall *web_call_of(int64_t word) {
    return (WebCall *)(intptr_t)small_value(word);
}

static void web_call_query(WebCall *call) {
    size_t room = 0;
    const char *at = call->request->query;
    while (*at != '\0') {
        const char *end = strchr(at, '&');
        if (end == NULL) {
            end = at + strlen(at);
        }
        if (end > at) {
            if (call->query_count + 2 > room) {
                room = room == 0 ? 8 : room * 2;
                call->query = realloc(call->query, room * sizeof(String *));
                if (call->query == NULL) {
                    out_of_memory();
                }
            }
            const char *equal = memchr(at, '=', (size_t)(end - at));
            const char *name_end = equal == NULL ? end : equal;
            size_t length;
            char *name = web_decode(at, (size_t)(name_end - at), true, &length);
            call->query[call->query_count++] = web_string_clean(name, length);
            free(name);
            if (equal == NULL) {
                call->query[call->query_count++] = web_string_clean("", 0);
            } else {
                char *value = web_decode(equal + 1, (size_t)(end - equal - 1), true, &length);
                call->query[call->query_count++] = web_string_clean(value, length);
                free(value);
            }
        }
        at = *end == '\0' ? end : end + 1;
    }
}

static void web_let_go(WebCall *call) {
    if (call->found) {
        free(call->held.head.bytes);
        free(call->held.owned);
        if (call->held.descriptor >= 0) {
            close(call->held.descriptor);
        }
        call->found = false;
    }
}

static void web_call_free(WebCall *call) {
    web_let_go(call);
    free(call->parts.bytes);
    for (size_t index = 0; index < call->query_count; index++) {
        destrier_release(call->query[index]);
    }
    free(call->query);
    if (call->replied) {
        destrier_release(call->reason);
        destrier_release(call->headers);
        destrier_release(call->body);
    }
}

// `server_request_text(request, part)`: the method (0), the path (1) or
// the client's address (2).
String *destrier_server_request_text(int64_t word, int64_t part_word) {
    WebCall *call = web_call_of(word);
    const char *text = "";
    switch (small_value(part_word)) {
    case 0: text = call->request->method; break;
    case 1: text = call->request->path; break;
    case 2: text = call->connection->client; break;
    }
    return web_string_clean(text, strlen(text));
}

// `server_request_connection(request)`: the connection it came on.
int64_t destrier_server_request_connection(int64_t word) {
    return small_word(web_call_of(word)->connection->id);
}

// `server_request_body(request)`: the body's bytes (none for a multipart
// form, whose parts are asked for apart).
String *destrier_server_request_body(int64_t word) {
    WebCall *call = web_call_of(word);
    if (call->multipart) {
        return destrier_string_new("", 0);
    }
    return destrier_string_new(call->request->body == NULL ? "" : call->request->body,
                               (int64_t)call->request->body_length);
}

// `server_request_headers(request)`: the headers by name (in small
// letters), the values of a name sent more than once joined by ", ". The
// compiler passes the empty map to fill.
Map *destrier_server_request_headers(int64_t word, Map *map) {
    WebRequest *request = web_call_of(word)->request;
    for (size_t index = 0; index < request->header_count; index++) {
        const char *name = request->names[index];
        bool earlier = false;
        for (size_t before = 0; before < index; before++) {
            if (strcmp(request->names[before], name) == 0) {
                earlier = true;
                break;
            }
        }
        if (earlier) {
            continue;
        }
        String *value;
        size_t later = index + 1;
        while (later < request->header_count && strcmp(request->names[later], name) != 0) {
            later++;
        }
        if (later == request->header_count) {
            value = web_string_clean(request->values[index], strlen(request->values[index]));
        } else {
            WebText joined = {0};
            for (size_t at = index; at < request->header_count; at++) {
                if (strcmp(request->names[at], name) == 0) {
                    if (at > index) {
                        web_add(&joined, ", ", 2);
                    }
                    // Each value cleaned on its own, as when it was a field.
                    String *one = web_string_clean(request->values[at], strlen(request->values[at]));
                    web_add(&joined, one->bytes, (size_t)one->length);
                    destrier_release(one);
                }
            }
            value = destrier_string_new(joined.bytes, (int64_t)joined.length);
            free(joined.bytes);
        }
        String *key = web_string_clean(name, strlen(name));
        map = destrier_map_with_owned(map, &key, &value);
    }
    return map;
}

// `server_request_query(request)`: each query parameter's values, in
// order. The compiler passes the empty map to fill and the lists' element
// type.
Map *destrier_server_request_query(int64_t word, Map *map, const TypeInfo *info) {
    WebCall *call = web_call_of(word);
    for (size_t index = 0; index < call->query_count; index += 2) {
        String *name = call->query[index];
        bool earlier = false;
        for (size_t before = 0; before < index; before += 2) {
            if (destrier_compare_string(&call->query[before], &name) == 0) {
                earlier = true;
                break;
            }
        }
        if (earlier) {
            continue;
        }
        Pieces values = {0};
        for (size_t at = index; at < call->query_count; at += 2) {
            if (at == index || destrier_compare_string(&call->query[at], &name) == 0) {
                destrier_retain(call->query[at + 1]);
                pieces_add_string(&values, info, call->query[at + 1]);
            }
        }
        List *list = pieces_finish(&values, info);
        destrier_retain(name);
        map = destrier_map_with_owned(map, &name, &list);
    }
    return map;
}

static void web_map_add(Map **map, const char *name, String *value) {
    String *key = destrier_string_new(name, (int64_t)strlen(name));
    *map = destrier_map_with_owned(*map, &key, &value);
}

// `server_request_attributes(request, languages)`: what the server
// attaches to the request: "scheme", "query" (the query's names and values
// as fields, for `query_values`), "languages" (taken over) and, for a
// multipart form, "form" ("@" and the call to ask for its parts). The
// compiler passes the empty map to fill.
Map *destrier_server_request_attributes(int64_t word, String *languages, Map *map) {
    WebCall *call = web_call_of(word);
    WebText query = {0};
    for (size_t index = 0; index < call->query_count; index++) {
        web_add_length(&query, (size_t)call->query[index]->length);
        web_add(&query, call->query[index]->bytes, (size_t)call->query[index]->length);
    }
    bool secure = call->connection->secure;
    web_map_add(&map, "scheme",
                destrier_string_new(secure ? "https" : "http", secure ? 5 : 4));
    web_map_add(&map, "query", destrier_string_new(query.bytes == NULL ? "" : query.bytes,
                                                   (int64_t)query.length));
    free(query.bytes);
    web_map_add(&map, "languages", languages);
    if (call->multipart) {
        char given[32];
        int length = snprintf(given, sizeof given, "@%lld", (long long)(intptr_t)call);
        web_map_add(&map, "form", destrier_string_new(given, length));
    }
    return map;
}

// `server_reply(request, status, reason, headers, body)`: the response,
// kept for the server to send; gives "". Takes over its arguments.
String *destrier_server_reply(int64_t word, int64_t status_word, String *reason, Map *headers,
                              String *body) {
    WebCall *call = web_call_of(word);
    if (call->replied) {
        destrier_release(call->reason);
        destrier_release(call->headers);
        destrier_release(call->body);
    }
    call->replied = true;
    call->status = is_small(status_word) ? small_value(status_word) : 0;
    call->reason = reason;
    call->headers = headers;
    call->body = body;
    return destrier_string_new("", 0);
}

// The header that marks a response as a file's (see web_state_file): never
// sent.
#define WEB_FILE_MARK "x-destrier-file"

// Whether the response's headers still have the mark.
static bool web_marked(const MapNode *node) {
    if (node == NULL) {
        return false;
    }
    const String *name = *(String *const *)node->entry;
    return (name->length == sizeof WEB_FILE_MARK - 1 &&
            memcmp(name->bytes, WEB_FILE_MARK, sizeof WEB_FILE_MARK - 1) == 0) ||
           web_marked(node->left) || web_marked(node->right);
}

// The headers of a `Map<String, String>`, in key order, into the head.
static void web_head_map(WebHead *head, const MapNode *node, int64_t offset) {
    while (node != NULL) {
        web_head_map(head, node->left, offset);
        String *name = *(String *const *)node->entry;
        String *value = *(String *const *)(node->entry + offset);
        if (name->length != sizeof WEB_FILE_MARK - 1 ||
            memcmp(name->bytes, WEB_FILE_MARK, sizeof WEB_FILE_MARK - 1) != 0) {
            web_head_header(head, name->bytes, (size_t)name->length, value->bytes,
                            (size_t)value->length);
        }
        node = node->right;
    }
}

static void web_state_field(WebText *out, const char *bytes, size_t length) {
    web_add_length(out, length);
    web_add(out, bytes, length);
}

// `server_state("parts", call)`: the parts of the request's multipart form
// as fields, its files written to temporary files the first time. Nothing
// when the body is not one.
static void web_state_parts(const char *call_text, WebText *out) {
    WebCall *call = (WebCall *)(intptr_t)strtoll(call_text, NULL, 10);
    if (call == NULL || !call->multipart) {
        return;
    }
    static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
    pthread_mutex_lock(&lock);
    if (!call->parsed) {
        call->parsed = true;
        WebRequest *request = call->request;
        if (!web_multipart(web_header(request, "content-type"), request->body,
                           request->body_length, &call->parts, &call->connection->uploads,
                           &call->connection->upload_count)) {
            call->parts.length = 0;
        }
    }
    pthread_mutex_unlock(&lock);
    if (call->parts.length > 0) {
        web_add(out, call->parts.bytes, call->parts.length);
    }
}

// `server_state("file", call, pages)`: the file served at the request's
// path, for the app's middleware to see before it is sent. `pages` looks
// for the frontend's pages, once no route answered; else for its other
// files and those of `files` and the media folder. Writes its status,
// reason and headers as fields, or nothing. Its body stays here: a large
// file is never read into the program.
static void web_state_file(char *call_text, bool pages, WebText *out) {
    WebCall *call = (WebCall *)(intptr_t)strtoll(call_text, NULL, 10);
    if (call == NULL) {
        return;
    }
    web_let_go(call);
    WebConnection *connection = call->connection;
    call->held = (WebFound){.descriptor = -1};
    connection->holding = &call->held;
    int status = 0;
    if (!pages) {
        if (!web_static(connection, call->request, true, &status)) {
            status = 0;
        }
    }
#ifdef DESTRIER_FRONTEND
    else {
        status = web_frontend_file(connection, call->request, true, true);
        if (status == 0) {
            status = web_page_route(connection, call->request, true);
        }
    }
#endif
    connection->holding = NULL;
    call->found = true;
    if (status == 0) {
        web_let_go(call);
        return;
    }
    call->held.status = status;
    char number[16];
    snprintf(number, sizeof number, "%d", status);
    web_state_field(out, number, strlen(number));
    // The head's first line ends with the reason, after "HTTP/1.1 200 ".
    // The server writes some of the others itself.
    static const char *const own[] = {"content-length", "date", "server", "connection"};
    const char *at = call->held.head.bytes;
    const char *end = at + call->held.head.length;
    const char *line = memmem(at, (size_t)(end - at), "\r\n", 2);
    web_state_field(out, at + 13, (size_t)(line - at) - 13);
    while ((at = memmem(at, (size_t)(end - at), "\r\n", 2)) != NULL) {
        at += 2;
        const char *colon = memchr(at, ':', (size_t)(end - at));
        const char *stop = memmem(at, (size_t)(end - at), "\r\n", 2);
        if (colon == NULL || stop == NULL || colon > stop) {
            break;
        }
        bool mine = false;
        for (size_t index = 0; index < sizeof own / sizeof own[0]; index++) {
            mine = mine || (strlen(own[index]) == (size_t)(colon - at) &&
                            memcmp(own[index], at, (size_t)(colon - at)) == 0);
        }
        if (!mine) {
            web_state_field(out, at, (size_t)(colon - at));
            web_state_field(out, colon + 2, (size_t)(stop - colon - 2));
        }
        at = stop;
    }
}

// Sends the file found, with the status and headers the app answered.
static int web_send_held(WebConnection *connection, WebCall *call, bool keep_alive) {
    WebFound *held = &call->held;
    WebHead head;
    web_head_start(&head, call->status, call->reason->bytes, (size_t)call->reason->length);
    web_head_map(&head, call->headers->root, value_offset(call->headers->key_type));
    WebText *text = &head.text;
    int status = head.status;
    bool bodiless = status < 200 || status == 204 || status == 304;
    if (!bodiless) {
        web_add_format(text, "content-length: %lld\r\n", held->length);
    }
    if (head.has_server) {
        web_add_date(text);
        web_add_c(text, keep_alive ? "connection: keep-alive\r\n" : "connection: close\r\n");
    } else {
        web_add_common_headers(text, keep_alive);
    }
    web_add(text, "\r\n", 2);
    bool sent = web_send(connection, text->bytes, text->length);
    if (!text->borrowed) {
        free(text->bytes);
    }
    if (sent && !bodiless && !connection->head_only) {
        if (held->descriptor >= 0) {
            web_send_open_file(connection, held->descriptor, held->length);
        } else {
            web_send(connection, held->bytes, (size_t)held->length);
        }
    }
    return status;
}

// Sends the response `server_reply` kept. Gives its status.
static int web_send_reply(WebConnection *connection, WebCall *call, bool keep_alive) {
    WebHead head;
    web_head_start(&head, call->status, call->reason->bytes, (size_t)call->reason->length);
    web_head_map(&head, call->headers->root, value_offset(call->headers->key_type));
    return web_head_send(connection, &head, call->body->bytes, (size_t)call->body->length,
                         keep_alive);
}

// ----- Logging ---------------------------------------------------------------------------

// One line per request, through the server's logger (`Server(logger =
// ...)`): an error for a 5xx answer, else info.
static void web_log(WebConnection *connection, const char *method, const char *path, int status,
                    int64_t started) {
    if (!log_server_on) {
        return;
    }
    int64_t tenths = (now() - started + 50000) / 100000;
    // "GET /path" on the stack when it fits.
    size_t method_length = strlen(method);
    size_t path_length = strlen(path);
    char room[256];
    char *message = method_length + path_length + 2 <= sizeof room
                        ? room
                        : allocate_bytes(method_length + path_length + 2);
    memcpy(message, method, method_length);
    message[method_length] = ' ';
    memcpy(message + method_length + 1, path, path_length + 1);
    char status_text[16];
    status_text[whole_digits(status_text, status)] = '\0';
    char duration_text[32];
    size_t whole = whole_digits(duration_text, tenths / 10);
    duration_text[whole] = '.';
    duration_text[whole + 1] = (char)('0' + tenths % 10);
    duration_text[whole + 2] = '\0';
    LogField fields[] = {
        {"status", status_text, true},
        {"milliseconds", duration_text, true},
        {"client", connection->client, false},
    };
    log_server_line(status >= 500 ? LOG_ERROR : LOG_INFO, message, fields, 3);
    if (message != room) {
        free(message);
    }
}

// Writes out what the handler printed. Only when there is something:
// `fflush` takes the lock on `stdout`, which every connection would wait on.
static void web_flush_output(void) {
#ifdef __GLIBC__
    if (__fpending(stdout) == 0) {
        return;
    }
#endif
    fflush(stdout);
}

// Answers a request (not a websocket's). Gives its status for the log, and
// clears `keep_alive` when the connection must close after it.
static int web_answer_request(WebConnection *connection, WebRequest *request, bool *keep_alive) {
    int status = 0;
    // With middleware, the app asks for the file itself (web_state_file).
    if (!web_layered && web_static(connection, request, *keep_alive, &status)) {
        return status;
    }
    const char *type = web_header(request, "content-type");
    bool multipart = type != NULL && strncasecmp(type, "multipart/form-data", 19) == 0;
    if (multipart && web_multipart_count(type, request->body, request->body_length) >
                         WEB_MULTIPART_PARTS) {
        web_refuse(connection, 413, web_reason(413));
        *keep_alive = false;
        return 413;
    }
    web_turn_begin();
    WebCall call = {connection, request};
    // A multipart form is read once a handler asks for it (see
    // `web_state_parts`): a request no route takes, or that the middleware
    // refuses, writes no files.
    call.multipart = multipart;
    web_call_query(&call);
    int64_t word = small_word((int64_t)(intptr_t)&call);
    String *response = web_call_closure(web_request_answer, web_request_adapter, &word);
    if (response != NULL && !call.replied && !connection->stream_started) {
        // `request` gives "" once it replied: anything else is a mistake.
        destrier_release(response);
        response = NULL;
    }
    if (response == NULL) {
        status = 500;
        if (!connection->stream_started) {
            web_refuse(connection, 500, "Internal Server Error");
        }
        *keep_alive = false;
    } else if (connection->stream_started) {
        status = 200;
        if (connection->http10) {
            *keep_alive = false;
        } else {
            static const char last[] = "0\r\n\r\n";
            web_send(connection, last, sizeof last - 1);
        }
        destrier_release(response);
    } else {
        destrier_release(response);
        // Not when the app changed the status: a refusal must not send the
        // file with it.
        if (call.found && call.body->length == 0 && call.status == call.held.status &&
            web_marked(call.headers->root)) {
            status = web_send_held(connection, &call, *keep_alive);
            web_call_free(&call);
            web_turn_end();
            web_delete_uploads(connection);
            return status;
        }
#ifdef DESTRIER_FRONTEND
        int page_status = 0;
        if (call.status == 404 && !web_layered) {
            page_status = web_frontend_file(connection, request, *keep_alive, true);
        }
        if (page_status == 0 && call.status == 404 && !web_layered) {
            page_status = web_page_route(connection, request, *keep_alive);
        }
        if (page_status != 0) {
            status = page_status;
        } else if (call.status == 404 && web_embedded("!routes") != NULL &&
                   (strcmp(request->method, "GET") == 0 || strcmp(request->method, "HEAD") == 0)) {
            // Another `Accept` might have got the page (web_page_route):
            // a cache must not give this answer to a browser.
            WebHead head;
            web_head_start(&head, call.status, call.reason->bytes, (size_t)call.reason->length);
            web_head_map(&head, call.headers->root, value_offset(call.headers->key_type));
            web_head_header(&head, "vary", 4, "accept", 6);
            status = web_head_send(connection, &head, call.body->bytes,
                                   (size_t)call.body->length, *keep_alive);
        } else {
            status = web_send_reply(connection, &call, *keep_alive);
        }
#else
        status = web_send_reply(connection, &call, *keep_alive);
#endif
    }
    web_call_free(&call);
    web_turn_end();
    web_delete_uploads(connection);
    return status;
}

// When a connection closes unless more comes: a quiet one after a minute; one
// whose request is arriving after WEB_READ_MILLISECONDS without a byte, or
// once the request is slower than WEB_READ_BYTES_PER_SECOND.
static int64_t web_read_deadline(WebConnection *connection, int64_t moment, bool waiting) {
    if (waiting) {
        connection->arriving_since = 0;
        return moment + (int64_t)WEB_IDLE_MILLISECONDS * 1000000;
    }
    if (connection->arriving_since == 0) {
        connection->arriving_since = moment;
    }
    int64_t quiet = moment + (int64_t)WEB_READ_MILLISECONDS * 1000000;
    int64_t slow = connection->arriving_since + (int64_t)WEB_READ_MILLISECONDS * 1000000 +
                   (int64_t)web_buffered(connection) * 1000000000 / WEB_READ_BYTES_PER_SECOND;
    return slow < quiet ? slow : quiet;
}

// Answers the requests buffered, one after the other. False when the
// connection should close.
static bool web_http_serve(WebConnection *connection, unsigned wanted) {
    if (web_tls != NULL && !connection->handshaken) {
        // As much of the handshake as has come; the rest when it comes, so
        // a slow client holds no thread.
        if (connection->tls == NULL) {
            connection->tls = destrier_tls_accept(web_tls, connection->socket);
        }
        int done = connection->tls == NULL ? -1 : destrier_tls_shake(connection->tls);
        if (done < 0 || (wanted & WEB_WANT_STOP)) {
            return false;
        }
        if (done == 0) {
            // (Its bytes do not count: the whole handshake has one deadline,
            // the one a new connection has.)
            return !(wanted & WEB_WANT_TIME) || now() < connection->deadline;
        }
        connection->handshaken = true;
        wanted |= WEB_WANT_READ;
    }
    if (wanted & WEB_WANT_READ) {
        web_take(connection);
    }
    for (;;) {
        if (connection->failed) {
            return false;
        }
        WebRequest request = {0};
        int read = web_read_request(connection, &request);
        if (read == 0) {
            // Not all there: what came while the last one was answered,
            // without a round through the poller.
            // Only when part of one is here: a client that waits for each
            // answer has sent nothing more, and the poller says when it has.
            if (!connection->ended && web_buffered(connection) > 0 && web_take(connection)) {
                continue;
            }
            break;
        }
        int64_t started = now();
        web_known_client(connection, &request);
        if (read != 1) {
            web_refuse(connection, read, web_reason(read));
            web_log(connection, request.method != NULL ? request.method : "-",
                    request.path != NULL ? request.path : "-", read, started);
            web_request_free(&request);
            return false;
        }
        bool keep_alive = request.keep_alive && !web_stopping() && !connection->ended;
        connection->head_only = strcmp(request.method, "HEAD") == 0;
        connection->stream_started = false;
        if (web_wants_socket(&request)) {
            size_t index = 0;
            while (index < web_sockets.count &&
                   !web_path_fits(web_sockets.items[index], request.path)) {
                index++;
            }
            if (index < web_sockets.count) {
                web_log(connection, "WEBSOCKET", request.path, 101, started);
                bool open = web_socket_open(connection, &request, index);
                web_request_free(&request);
                if (open) {
                    // Frames may have come with the upgrade request.
                    open = web_socket_frames(connection);
                    connection->deadline = now() + (int64_t)WEB_PING_MILLISECONDS * 1000000;
                }
                return open;
            }
        }
        ServedRequest served;
        served_begin(&served, request.method, request.path, web_header(&request, "traceparent"));
        int status = web_answer_request(connection, &request, &keep_alive);
        web_log(connection, request.method, request.path, status, started);
        served_end(&served, status);
        web_flush_output();
        web_request_free(&request);
        if (!keep_alive) {
            return false;
        }
    }
    // What is left: a request not all there yet, or nothing.
    int64_t moment = now();
    bool waiting = web_buffered(connection) == 0;
    if (connection->ended || (wanted & WEB_WANT_STOP)) {
        return false;
    }
    if ((wanted & WEB_WANT_TIME) && moment >= connection->deadline) {
        if (!waiting) {
            web_refuse(connection, 400, web_reason(400));
        }
        return false;
    }
    if (wanted & WEB_WANT_READ) {
        connection->deadline = web_read_deadline(connection, moment, waiting);
    }
    return true;
}

// ----- The event loop ---------------------------------------------------------------------
//
// Every open connection waits in one poller (epoll on Linux, kqueue on macOS
// and the BSDs), reported once (EPOLLONESHOT, EV_DISPATCH) when it can be
// read. The server threads all wait on the poller: the one that takes a
// connection reads what came, and when that makes a whole request, answers
// it there and then (the handler runs on that thread), then hands the
// connection back to the poller. A connection that waits, for its next
// request or for the rest of one, holds no thread, and a slow client holds
// nobody up.
//
// There is a thread per core. A handler can wait long (on a database, a
// fetch, a file claimed by another request, a sleep) and hold its thread:
// so when no thread waits on the poller, a thread that has been on one
// connection for a while and was seen waiting twice in a row (not running
// or ready to run: the system says) gets a new thread to stand in for it.
// The thread that waits for the signal to stop looks, every
// WEB_STUCK_MILLISECONDS. Threads with nothing to do for a while end, down
// to one per core. Threads busy computing get no others: there would be
// more threads than cores.
//
// A connection is had by one thread at a time (`busy`). What else needs it
// (topic messages for a websocket, a deadline, the server stopping) is
// noted in `wanted`; if nobody has it, the connection goes to the ready
// queue, which the poller reports through a pipe. The thread that has it
// looks at `wanted` again before giving it back.
//
// Connections live in slots that are never freed; the poller is given a
// slot's number and generation, so a report about a connection that has
// since closed is recognized and dropped.

#define WEB_SLOTS_PER_CHUNK 1024
#define WEB_CHUNKS 4096  // up to 4 million connections
#define WEB_TOKEN_LISTENER 1u
#define WEB_TOKEN_READY 2u
#define WEB_MOST_WORKERS 4096
#define WEB_IDLE_WORKER_ROUNDS 30  // a thread with nothing to do for 30 s ends
#define WEB_STUCK_MILLISECONDS 10

static WebConnection *web_chunks[WEB_CHUNKS];
static _Atomic uint32_t web_slot_count = 0;  // slots made (grown under `web_lock`)
static uint32_t *web_free_slots = NULL;
static uint32_t web_free_count = 0;
static uint32_t web_free_room = 0;
static int web_poller = -1;
static int web_listener = -1;
static int web_ready_pipe[2] = {-1, -1};
static pthread_mutex_t web_ready_lock = PTHREAD_MUTEX_INITIALIZER;
static WebConnection **web_ready = NULL;  // from `web_ready_first` to `web_ready_count`
static size_t web_ready_first = 0;
static size_t web_ready_count = 0;
static size_t web_ready_room = 0;
static _Atomic int web_waiting = 0;  // threads waiting on the poller
// When each thread took what it works on, 0 while it waits; by thread
// number, under `web_lock` for `web_worker_used`.
static _Atomic int64_t web_busy_since[WEB_MOST_WORKERS];
static bool web_worker_used[WEB_MOST_WORKERS];
// How the system names each thread, and how often in a row it was seen
// waiting on the same connection.
#if defined(__linux__)
static _Atomic int64_t web_worker_system_id[WEB_MOST_WORKERS];
#elif defined(__APPLE__)
static _Atomic mach_port_t web_worker_system_id[WEB_MOST_WORKERS];
#endif
static int web_worker_waits[WEB_MOST_WORKERS];
static int64_t web_worker_seen_since[WEB_MOST_WORKERS];
static int web_worker_numbers = 0;  // numbers ever given
static int web_least_workers = 1;

static WebConnection *web_slot(uint32_t slot) {
    return &web_chunks[slot / WEB_SLOTS_PER_CHUNK][slot % WEB_SLOTS_PER_CHUNK];
}

static uint64_t web_token(WebConnection *connection) {
    return ((uint64_t)connection->generation << 32) | ((uint64_t)connection->slot + 3);
}

static void web_epoll_close_any(int poller) {
#if WEB_EPOLL
    web_epoll_close(poller);
#else
    close(poller);
#endif
}

static bool web_poller_open(void) {
#if WEB_EPOLL
    web_poller = web_epoll_create1(EPOLL_CLOEXEC);
#else
    web_poller = kqueue();
    if (web_poller >= 0) {
        web_close_on_exec(web_poller);
    }
#endif
    return web_poller >= 0;
}

// Asks the poller to report `descriptor` once when it can be read: for the
// first time (`first`), or again.
static bool web_poller_watch(int descriptor, uint64_t token, bool first) {
#if WEB_EPOLL
    struct epoll_event event;
    memset(&event, 0, sizeof event);
    event.events = EPOLLIN | EPOLLONESHOT;
    event.data.u64 = token;
    return web_epoll_ctl(web_poller, first ? EPOLL_CTL_ADD : EPOLL_CTL_MOD, descriptor, &event) ==
           0;
#else
    struct kevent event;
    EV_SET(&event, (uintptr_t)descriptor, EVFILT_READ,
           first ? (EV_ADD | EV_DISPATCH) : (EV_ENABLE | EV_DISPATCH), 0, 0,
           (void *)(uintptr_t)token);
    return kevent(web_poller, &event, 1, NULL, 0, NULL) == 0;
#endif
}

// Connections are watched edge-triggered with epoll: told about once when
// bytes come, and never asked again (no system call per request). A thread
// that has the connection reads until the socket is empty (or the buffer
// full, `unread`); bytes that come after are a new edge. Reports that come
// while a thread has it only set `wanted` (see `web_take_readable`).
#if defined(__linux__) && !defined(DESTRIER_KQUEUE) && !defined(DESTRIER_WINDOWS)
#define WEB_EDGE 1
#else
#define WEB_EDGE 0
#endif

static bool web_poller_watch_connection(int descriptor, uint64_t token, bool first) {
#if WEB_EDGE
    if (!first) {
        return true;
    }
    struct epoll_event event;
    memset(&event, 0, sizeof event);
    event.events = EPOLLIN | EPOLLET;
    event.data.u64 = token;
    return web_epoll_ctl(web_poller, EPOLL_CTL_ADD, descriptor, &event) == 0;
#else
    return web_poller_watch(descriptor, token, first);
#endif
}

static void web_poller_forget(int descriptor) {
#if WEB_EPOLL
    struct epoll_event event;
    memset(&event, 0, sizeof event);
    web_epoll_ctl(web_poller, EPOLL_CTL_DEL, descriptor, &event);
#else
    struct kevent event;
    EV_SET(&event, (uintptr_t)descriptor, EVFILT_READ, EV_DELETE, 0, 0, NULL);
    kevent(web_poller, &event, 1, NULL, 0, NULL);
#endif
}

// Reports taken from the poller together, beyond the one the thread that
// took them answers first: the next thread to look for work takes them
// here, before asking the poller (a system call per request saved under
// load). When threads wait on the poller meanwhile, one is woken for them
// through the ready pipe.
#define WEB_BATCH 32
static pthread_mutex_t web_pending_lock = PTHREAD_MUTEX_INITIALIZER;
static uint64_t web_pending[WEB_BATCH * 64];
static size_t web_pending_first = 0;
static _Atomic size_t web_pending_count = 0;  // from web_pending_first

static bool web_pending_take(uint64_t *token) {
    if (atomic_load_explicit(&web_pending_count, memory_order_relaxed) == 0) {
        return false;
    }
    pthread_mutex_lock(&web_pending_lock);
    size_t count = atomic_load(&web_pending_count);
    bool took = count > 0;
    if (took) {
        *token = web_pending[web_pending_first++];
        atomic_store(&web_pending_count, count - 1);
        if (count == 1) {
            web_pending_first = 0;
        }
    }
    pthread_mutex_unlock(&web_pending_lock);
    return took;
}

// Keeps reports for other threads. Gives those that did not fit back
// (how many were kept).
static size_t web_pending_keep(const uint64_t *tokens, size_t count) {
    pthread_mutex_lock(&web_pending_lock);
    size_t held = atomic_load(&web_pending_count);
    size_t room = sizeof web_pending / sizeof web_pending[0];
    if (web_pending_first > 0 && web_pending_first + held + count > room) {
        memmove(web_pending, web_pending + web_pending_first, held * sizeof(uint64_t));
        web_pending_first = 0;
    }
    size_t kept = count;
    if (web_pending_first + held + kept > room) {
        kept = room - web_pending_first - held;
    }
    memcpy(web_pending + web_pending_first + held, tokens, kept * sizeof(uint64_t));
    atomic_store(&web_pending_count, held + kept);
    pthread_mutex_unlock(&web_pending_lock);
    return kept;
}

// Reports that did not fit in `web_pending`: the thread that took them
// answers them itself, first.
static _Thread_local uint64_t web_mine[WEB_BATCH];
static _Thread_local size_t web_mine_count = 0;

static void web_take_later(uint64_t token) {
    web_mine[web_mine_count++] = token;
}

// The next report this thread answers without asking the poller: its own,
// then those kept for any thread.
static bool web_take_kept(uint64_t *token) {
    if (web_mine_count > 0) {
        *token = web_mine[--web_mine_count];
        return true;
    }
    return web_pending_take(token);
}

// Waits for reports: 1 (and the token of the first; the others are kept
// for other threads), 0 after `milliseconds`.
static int web_poller_wait(uint64_t *token, int milliseconds) {
    uint64_t tokens[WEB_BATCH];
    int got;
#if WEB_EPOLL
    struct epoll_event events[WEB_BATCH];
    got = web_epoll_wait(web_poller, events, WEB_BATCH, milliseconds);
    for (int index = 0; index < got; index++) {
        tokens[index] = events[index].data.u64;
    }
#else
    struct kevent events[WEB_BATCH];
    struct timespec limit = {milliseconds / 1000, (long)(milliseconds % 1000) * 1000000};
    got = kevent(web_poller, NULL, 0, events, WEB_BATCH, &limit);
    for (int index = 0; index < got; index++) {
        tokens[index] = (uint64_t)(uintptr_t)events[index].udata;
    }
#endif
    if (got <= 0) {
        return 0;
    }
    // The ready pipe's own report is never kept for another thread: until it
    // is answered the pipe is not watched, and the byte written below would
    // wake nobody, however many threads wait.
    for (int index = 1; index < got; index++) {
        if (tokens[index] == WEB_TOKEN_READY) {
            tokens[index] = tokens[0];
            tokens[0] = WEB_TOKEN_READY;
            break;
        }
    }
    *token = tokens[0];
    if (got > 1) {
        size_t kept = web_pending_keep(tokens + 1, (size_t)got - 1);
        // Reports that did not fit: answered by this thread, after.
        for (size_t index = 1 + kept; index < (size_t)got; index++) {
            web_take_later(tokens[index]);
        }
        if (atomic_load(&web_waiting) > 0) {
            char byte = 1;
            ssize_t written = web_pipe_write(web_ready_pipe[1], &byte, 1);
            (void)written;  // a full pipe is readable anyway
        }
    }
    return 1;
}

// The connections open from each public address (`Server(client_connections
// = ...)`), under `web_lock`.
typedef struct WebClient {
    char network[64];
    int count;
    struct WebClient *next;
} WebClient;

#define WEB_CLIENT_BUCKETS 4096
static WebClient *web_clients[WEB_CLIENT_BUCKETS];

// An address as limits count it: an IPv6 address's first 64 bits, since one
// customer has them all; any other as it is.
static void web_client_network(const char *address, char network[64]) {
    unsigned char bytes[16];
    static const unsigned char mapped[12] = {0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff};
    snprintf(network, 64, "%s", address);
    if (strchr(address, ':') == NULL || inet_pton(AF_INET6, address, bytes) != 1) {
        return;
    }
    if (memcmp(bytes, mapped, sizeof mapped) == 0) {
        inet_ntop(AF_INET, bytes + 12, network, 64);
        return;
    }
    memset(bytes + 8, 0, 8);
    char text[48];
    if (inet_ntop(AF_INET6, bytes, text, sizeof text) != NULL) {
        snprintf(network, 64, "%s/64", text);
    }
}

// Counts a connection more or less for its address. False, without counting
// it, when there are as many as allowed. Called with `web_lock` held.
static bool web_client_count(const char *address, int change) {
    char network[64];
    web_client_network(address, network);
    WebClient **link = &web_clients[web_text_hash(network) % WEB_CLIENT_BUCKETS];
    while (*link != NULL && strcmp((*link)->network, network) != 0) {
        link = &(*link)->next;
    }
    WebClient *client = *link;
    if (client == NULL) {
        if (change < 0) {
            return true;
        }
        client = allocate_bytes(sizeof(WebClient));
        memset(client, 0, sizeof *client);
        memcpy(client->network, network, sizeof network);
        *link = client;
    }
    if (change > 0 && client->count >= web_client_most) {
        return false;
    }
    client->count += change;
    if (client->count <= 0) {
        *link = client->next;
        free(client);
    }
    return true;
}

// Whether the connections of this peer are limited: those of a public address
// calling the server itself. Behind proxies, every client has theirs, and a
// proxy is usually on a private address.
static bool web_client_limited(const struct sockaddr_storage *peer) {
    if (web_client_most <= 0 || web_proxies > 0) {
        return false;
    }
    if (peer->ss_family == AF_INET6) {
        struct sockaddr_in6 v6;
        memcpy(&v6, peer, sizeof v6);
        if (IN6_IS_ADDR_V4MAPPED(&v6.sin6_addr)) {
            return http_public_v4((const unsigned char *)&v6.sin6_addr + 12);
        }
    }
    return http_public_address((const struct sockaddr *)peer);
}

// A slot for a new connection, cleared. NULL when there are too many, in all
// or (when `limited`) from its address.
static WebConnection *web_slot_take(const char *address, bool limited) {
    pthread_mutex_lock(&web_lock);
    if (limited && !web_client_count(address, 1)) {
        pthread_mutex_unlock(&web_lock);
        return NULL;
    }
    if (web_free_count == 0) {
        if (web_slot_count >= (uint32_t)WEB_SLOTS_PER_CHUNK * WEB_CHUNKS) {
            if (limited) {
                web_client_count(address, -1);
            }
            pthread_mutex_unlock(&web_lock);
            return NULL;
        }
        size_t chunk = web_slot_count / WEB_SLOTS_PER_CHUNK;
        web_chunks[chunk] = calloc(WEB_SLOTS_PER_CHUNK, sizeof(WebConnection));
        if (web_chunks[chunk] == NULL) {
            out_of_memory();
        }
        if (web_free_room < web_slot_count + WEB_SLOTS_PER_CHUNK) {
            web_free_room = web_slot_count + WEB_SLOTS_PER_CHUNK;
            web_free_slots = realloc(web_free_slots, web_free_room * sizeof(uint32_t));
            if (web_free_slots == NULL) {
                out_of_memory();
            }
        }
        // Handed out lowest first.
        for (uint32_t index = WEB_SLOTS_PER_CHUNK; index > 0; index--) {
            uint32_t slot = web_slot_count + index - 1;
            WebConnection *connection = web_slot(slot);
            connection->slot = slot;
            pthread_mutex_init(&connection->lock, NULL);
            web_free_slots[web_free_count++] = slot;
        }
        atomic_store(&web_slot_count, web_slot_count + WEB_SLOTS_PER_CHUNK);
    }
    uint32_t slot = web_free_slots[--web_free_count];
    web_active++;
    pthread_mutex_unlock(&web_lock);
    return web_slot(slot);
}

// Puts a connection that nobody has (it is now `busy`) in the ready queue.
static void web_ready_push(WebConnection *connection) {
    pthread_mutex_lock(&web_ready_lock);
    if (web_ready_count == web_ready_room && web_ready_first > 0) {
        web_ready_count -= web_ready_first;
        memmove(web_ready, web_ready + web_ready_first, web_ready_count * sizeof(WebConnection *));
        web_ready_first = 0;
    }
    if (web_ready_count == web_ready_room) {
        web_ready_room = web_ready_room == 0 ? 64 : web_ready_room * 2;
        web_ready = realloc(web_ready, web_ready_room * sizeof(WebConnection *));
        if (web_ready == NULL) {
            out_of_memory();
        }
    }
    web_ready[web_ready_count++] = connection;
    pthread_mutex_unlock(&web_ready_lock);
    char byte = 1;
    ssize_t written = web_pipe_write(web_ready_pipe[1], &byte, 1);
    (void)written;  // a full pipe is readable anyway
}

// Something needs a connection: the thread that has it looks, or it goes to
// the ready queue.
static void web_want(WebConnection *connection, unsigned wanted) {
    pthread_mutex_lock(&connection->lock);
    if (!connection->in_use) {
        pthread_mutex_unlock(&connection->lock);
        return;
    }
    connection->wanted |= wanted;
    if (connection->busy) {
        pthread_mutex_unlock(&connection->lock);
        return;
    }
    connection->busy = true;
    pthread_mutex_unlock(&connection->lock);
    web_ready_push(connection);
}

// Closes a connection this thread has, and frees its slot.
static void web_end(WebConnection *connection) {
    if (connection->websocket) {
        web_leave(connection, NULL);
        web_socket_event(connection, connection->socket_index, "close",
                         &connection->socket_state, "", 0, "");
        web_leave(connection, NULL);
        web_flush_output();
    }
    // A program it started (a page's renderer) may share the socket, so
    // the poller is told, not left to see the socket closed.
    web_poller_forget(connection->socket);
    destrier_tls_end(connection->tls);
    socket_close(connection->socket);
    pthread_mutex_lock(&connection->lock);
    WebMessage *messages = connection->messages;
    char *buffer = connection->buffer;
    char *state = connection->socket_state;
    char *message = connection->socket_message.bytes;
    char *chunks = connection->chunks.bytes;
    bool counted = connection->counted;
    char address[64];
    memcpy(address, connection->address, sizeof address);
    uint32_t slot = connection->slot;
    // What is before the lock is cleared; the slot's number stays, and
    // its generation changes.
    memset(connection, 0, offsetof(WebConnection, lock));
    connection->socket = -1;
    connection->generation++;
    connection->in_use = false;
    connection->busy = false;
    connection->armed = false;
    connection->wanted = 0;
    pthread_mutex_unlock(&connection->lock);
    while (messages != NULL) {
        WebMessage *next = messages->next;
        free(messages->topic);
        free(messages->text);
        free(messages);
        messages = next;
    }
    free(buffer);
    free(state);
    free(message);
    free(chunks);
    pthread_mutex_lock(&web_lock);
    if (counted) {
        web_client_count(address, -1);
    }
    web_free_slots[web_free_count++] = slot;
    web_active--;
    pthread_cond_broadcast(&web_changed);
    pthread_mutex_unlock(&web_lock);
}

// Does what a connection this thread has needs, until nothing more does,
// then gives it back to the poller (or closes it).
static void web_serve(WebConnection *connection) {
    web_current = connection;
    for (;;) {
        pthread_mutex_lock(&connection->lock);
        if (connection->unread && web_buffered(connection) < web_buffer_most()) {
            // The buffer was full and has room again: no new edge would
            // say what still waits in the socket.
            connection->unread = false;
            connection->wanted |= WEB_WANT_READ;
        }
        unsigned wanted = connection->wanted;
        connection->wanted = 0;
        if (wanted == 0) {
            if (!connection->armed) {
                connection->armed = true;
                if (!web_poller_watch_connection(connection->socket, web_token(connection),
                                                 false)) {
                    connection->armed = false;
                    pthread_mutex_unlock(&connection->lock);
                    web_end(connection);
                    break;
                }
            }
            connection->busy = false;
            pthread_mutex_unlock(&connection->lock);
            break;
        }
        pthread_mutex_unlock(&connection->lock);
        bool open = connection->websocket ? web_socket_serve(connection, wanted)
                                          : web_http_serve(connection, wanted);
        if (!open) {
            web_end(connection);
            break;
        }
    }
    web_current = NULL;
}

static void web_address(struct sockaddr_storage *peer, char *out, size_t room);

static void web_accept(void) {
    for (int accepted = 0; accepted < 64 && !atomic_load(&web_closing); accepted++) {
        struct sockaddr_storage peer;
        socklen_t peer_length = sizeof peer;
        int client = accept(web_listener, (struct sockaddr *)&peer, &peer_length);
        if (client < 0) {
            if (errno == EINTR) {
                continue;
            }
            if (errno == EMFILE || errno == ENFILE) {
                struct timespec pause = {0, 10000000};
                nanosleep(&pause, NULL);
            }
            break;
        }
        web_close_on_exec(client);
        // Accepted sockets do not take the listener's O_NONBLOCK on Linux,
        // but do on macOS: reads never wait (MSG_DONTWAIT), sends do.
        socket_blocking(client, 1);
        int yes = 1;
        setsockopt(client, IPPROTO_TCP, TCP_NODELAY, &yes, sizeof yes);
#ifdef SO_NOSIGPIPE
        setsockopt(client, SOL_SOCKET, SO_NOSIGPIPE, &yes, sizeof yes);
#endif
        struct timeval limit = {WEB_READ_MILLISECONDS / 1000, 0};
        setsockopt(client, SOL_SOCKET, SO_SNDTIMEO, &limit, sizeof limit);
        char address[64];
        web_address(&peer, address, sizeof address);
        bool limited = web_client_limited(&peer);
        WebConnection *connection = web_slot_take(address, limited);
        if (connection == NULL) {
            socket_close(client);
            continue;
        }
        pthread_mutex_lock(&connection->lock);
        connection->socket = client;
        connection->id = atomic_fetch_add(&web_next_connection, 1);
        connection->in_use = true;
        connection->armed = true;
        connection->deadline = now() + (int64_t)WEB_IDLE_MILLISECONDS * 1000000;
        memcpy(connection->address, address, sizeof address);
        connection->counted = limited;
        bool watched = web_poller_watch_connection(client, web_token(connection), true);
        if (!watched) {
            connection->armed = false;
            connection->busy = true;
        }
        pthread_mutex_unlock(&connection->lock);
        if (!watched) {
            web_end(connection);
        }
    }
    pthread_mutex_lock(&web_lock);
    if (!atomic_load(&web_closing)) {
        web_poller_watch(web_listener, WEB_TOKEN_LISTENER, false);
    }
    pthread_mutex_unlock(&web_lock);
}

// Takes one connection from the ready queue.
static void web_take_ready(void) {
    char drained[256];
    while (web_pipe_read(web_ready_pipe[0], drained, sizeof drained) > 0) {
    }
    pthread_mutex_lock(&web_ready_lock);
    WebConnection *connection = NULL;
    if (web_ready_first < web_ready_count) {
        connection = web_ready[web_ready_first++];
    }
    if (web_ready_first == web_ready_count) {
        web_ready_first = web_ready_count = 0;
    }
    bool more = web_ready_count > 0;
    pthread_mutex_unlock(&web_ready_lock);
    // Reports kept for any thread (see `web_poller_wait`): this thread
    // takes one, the next waiting one is woken for the others.
    if (!more && atomic_load(&web_pending_count) > (connection == NULL ? 1u : 0u) &&
        atomic_load(&web_waiting) > 0) {
        more = true;
    }
    if (more) {
        char byte = 1;
        ssize_t written = web_pipe_write(web_ready_pipe[1], &byte, 1);
        (void)written;
    }
    web_poller_watch(web_ready_pipe[0], WEB_TOKEN_READY, false);
    if (connection != NULL) {
        web_serve(connection);
    }
}

static void web_take_readable(uint64_t token) {
    uint32_t slot = (uint32_t)(token & 0xFFFFFFFFu) - 3;
    uint32_t generation = (uint32_t)(token >> 32);
    if (slot >= atomic_load(&web_slot_count)) {
        return;
    }
    WebConnection *connection = web_slot(slot);
    pthread_mutex_lock(&connection->lock);
    if (!connection->in_use || connection->generation != generation) {
        pthread_mutex_unlock(&connection->lock);
        return;  // it closed since
    }
    connection->armed = WEB_EDGE;  // edge-triggered: it stays watched
    connection->wanted |= WEB_WANT_READ;
    if (connection->busy) {
        pthread_mutex_unlock(&connection->lock);
        return;
    }
    connection->busy = true;
    pthread_mutex_unlock(&connection->lock);
    web_serve(connection);
}

static void *web_worker_main(void *argument);

// Starts a server thread, unless there are many already.
static void web_add_worker(void) {
    pthread_mutex_lock(&web_lock);
    if (web_workers >= WEB_MOST_WORKERS || atomic_load(&web_leaving)) {
        pthread_mutex_unlock(&web_lock);
        return;
    }
    web_workers++;
    intptr_t number = 0;
    while (web_worker_used[number]) {
        number++;
    }
    web_worker_used[number] = true;
    atomic_store(&web_busy_since[number], 0);
    if (number >= web_worker_numbers) {
        web_worker_numbers = (int)number + 1;
    }
    pthread_mutex_unlock(&web_lock);
    pthread_attr_t attributes;
    pthread_attr_init(&attributes);
    pthread_attr_setdetachstate(&attributes, PTHREAD_CREATE_DETACHED);
    pthread_attr_setstacksize(&attributes, (size_t)64 * 1024 * 1024);
    pthread_t thread;
    destrier_sharing_forever();
    bool started = pthread_create(&thread, &attributes, web_worker_main, (void *)number) == 0;
    pthread_attr_destroy(&attributes);
    if (!started) {
        pthread_mutex_lock(&web_lock);
        web_worker_used[number] = false;
        web_workers--;
        pthread_cond_broadcast(&web_changed);
        pthread_mutex_unlock(&web_lock);
    }
}

// Whether a server thread waits (sleeping, on a lock, on the network):
// neither running nor ready to.
static bool web_worker_waits_now(int number) {
#if defined(__linux__)
    int64_t id = atomic_load(&web_worker_system_id[number]);
    if (id == 0) {
        return false;
    }
    char path[64];
    snprintf(path, sizeof path, "/proc/self/task/%" PRId64 "/stat", id);
    int descriptor = open(path, O_RDONLY | O_CLOEXEC);
    if (descriptor < 0) {
        return false;
    }
    char stat[512];
    ssize_t length = read(descriptor, stat, sizeof stat - 1);
    close(descriptor);
    if (length <= 0) {
        return false;
    }
    stat[length] = '\0';
    // "id (name) state ...": the name may hold anything, so from the last ')'.
    char *close_name = strrchr(stat, ')');
    return close_name != NULL && close_name[1] == ' ' && close_name[2] != 'R';
#elif defined(__APPLE__)
    mach_port_t port = atomic_load(&web_worker_system_id[number]);
    if (port == MACH_PORT_NULL) {
        return false;
    }
    thread_basic_info_data_t information;
    mach_msg_type_number_t count = THREAD_BASIC_INFO_COUNT;
    if (thread_info(port, THREAD_BASIC_INFO, (thread_info_t)&information, &count) !=
        KERN_SUCCESS) {
        return false;
    }
    return information.run_state != TH_STATE_RUNNING;
#else
    (void)number;
    return true;  // no way to tell: a long handler is taken to wait
#endif
}

// Starts threads for those that wait in a handler, when no thread waits on
// the poller.
static void web_look_at_workers(void) {
    pthread_mutex_lock(&web_lock);
    int numbers = web_worker_numbers;
    pthread_mutex_unlock(&web_lock);
    bool starved = atomic_load(&web_waiting) == 0;
    int64_t moment = now();
    int stuck = 0;
    for (int number = 0; number < numbers; number++) {
        int64_t since = atomic_load(&web_busy_since[number]);
        if (since == 0 || since != web_worker_seen_since[number] ||
            moment - since < (int64_t)WEB_STUCK_MILLISECONDS * 1000000 || !starved) {
            web_worker_seen_since[number] = since;
            web_worker_waits[number] = 0;
            continue;
        }
        if (!web_worker_waits_now(number)) {
            web_worker_waits[number] = 0;
            continue;
        }
        // Counted once: then it has its stand-in.
        if (++web_worker_waits[number] == 2) {
            stuck++;
        }
    }
    for (int index = 0; index < stuck; index++) {
        web_add_worker();
    }
}

// Leaves the thread's number for another thread.
static void web_worker_done(intptr_t number, bool counted) {
    serial_thread_end();
    pthread_mutex_lock(&web_lock);
    web_worker_used[number] = false;
    atomic_store(&web_busy_since[number], 0);
#if defined(__linux__) || defined(__APPLE__)
    atomic_store(&web_worker_system_id[number], 0);
#endif
    if (counted) {
        web_workers--;
    }
    pthread_cond_broadcast(&web_changed);
    pthread_mutex_unlock(&web_lock);
}

static void *web_worker_main(void *argument) {
    intptr_t number = (intptr_t)argument;
#if defined(__linux__)
    atomic_store(&web_worker_system_id[number], (int64_t)syscall(SYS_gettid));
#elif defined(__APPLE__)
    atomic_store(&web_worker_system_id[number], pthread_mach_thread_np(pthread_self()));
#endif
    serial_thread = true;
    prepare_thread_stack();
    int idle = 0;
    while (!atomic_load(&web_leaving)) {
        uint64_t token = 0;
        int got = 1;
        if (!web_take_kept(&token)) {
            // Counted as waiting before looking again: a thread that keeps
            // reports then either sees it waiting (and wakes it) or the
            // reports are seen here.
            atomic_fetch_add(&web_waiting, 1);
            if (!web_pending_take(&token)) {
                got = web_poller_wait(&token, 1000);
            }
            atomic_fetch_sub(&web_waiting, 1);
        }
        if (got == 0) {
            if (++idle < WEB_IDLE_WORKER_ROUNDS) {
                continue;
            }
            idle = 0;
            pthread_mutex_lock(&web_lock);
            bool leave = web_workers > web_least_workers;
            if (leave) {
                web_workers--;  // counted out now: two threads never both leave the last one
            }
            pthread_mutex_unlock(&web_lock);
            if (leave) {
                web_worker_done(number, false);
                return NULL;
            }
            continue;
        }
        idle = 0;
        atomic_store(&web_busy_since[number], now());
        if (token == WEB_TOKEN_LISTENER) {
            web_accept();
        } else if (token == WEB_TOKEN_READY) {
            web_take_ready();
        } else {
            web_take_readable(token);
        }
        atomic_store(&web_busy_since[number], 0);
    }
    web_worker_done(number, true);
    return NULL;
}

// Gives each connection nobody has that `wanted` concerns to a thread: the
// quiet ones whose deadline passed, or all (`everyone`).
static void web_sweep(unsigned wanted, bool everyone) {
    uint32_t count = atomic_load(&web_slot_count);
    int64_t moment = now();
    for (uint32_t slot = 0; slot < count; slot++) {
        WebConnection *connection = web_slot(slot);
        pthread_mutex_lock(&connection->lock);
        bool due = connection->in_use && (everyone || (!connection->busy &&
                                                       connection->deadline <= moment));
        pthread_mutex_unlock(&connection->lock);
        if (due) {
            web_want(connection, wanted);
        }
    }
}

// ----- Listening ------------------------------------------------------------------------

static String *web_problem(const char *format, ...) {
    char message[1024];
    va_list arguments;
    va_start(arguments, format);
    vsnprintf(message, sizeof message, format, arguments);
    va_end(arguments);
    return string_from_c(message);
}

static int web_listen(const char *host, int port, String **problem, int *bound_port) {
    struct addrinfo hints;
    memset(&hints, 0, sizeof hints);
    hints.ai_family = AF_UNSPEC;
    hints.ai_socktype = SOCK_STREAM;
    hints.ai_flags = AI_PASSIVE;
    char service[16];
    snprintf(service, sizeof service, "%d", port);
    struct addrinfo *found = NULL;
    int result = getaddrinfo(host[0] == '\0' ? NULL : host, service, &hints, &found);
    if (result != 0) {
        *problem = web_problem("cannot listen on %s:%d: %s", host, port, gai_strerror(result));
        return -1;
    }
    int listener = -1;
    int last_error = 0;
    for (struct addrinfo *address = found; address != NULL; address = address->ai_next) {
        listener = socket(address->ai_family, address->ai_socktype, address->ai_protocol);
        if (listener < 0) {
            last_error = errno;
            continue;
        }
        web_close_on_exec(listener);
#ifndef DESTRIER_WINDOWS
        // (On Windows it would let another program take the port.)
        int yes = 1;
        setsockopt(listener, SOL_SOCKET, SO_REUSEADDR, &yes, sizeof yes);
#endif
        if (bind(listener, address->ai_addr, address->ai_addrlen) == 0 &&
            listen(listener, 512) == 0) {
            break;
        }
        last_error = errno;
        socket_close(listener);
        listener = -1;
    }
    freeaddrinfo(found);
    if (listener < 0) {
        *problem = web_problem("cannot listen on %s:%d: %s", host, port, strerror(last_error));
        return -1;
    }
    struct sockaddr_storage bound;
    socklen_t bound_length = sizeof bound;
    *bound_port = port;
    if (getsockname(listener, (struct sockaddr *)&bound, &bound_length) == 0) {
        if (bound.ss_family == AF_INET) {
            *bound_port = ntohs(((struct sockaddr_in *)&bound)->sin_port);
        } else if (bound.ss_family == AF_INET6) {
            *bound_port = ntohs(((struct sockaddr_in6 *)&bound)->sin6_port);
        }
    }
    return listener;
}

static void web_address(struct sockaddr_storage *peer, char *out, size_t room) {
    if (peer->ss_family == AF_INET) {
        inet_ntop(AF_INET, &((struct sockaddr_in *)peer)->sin_addr, out, (socklen_t)room);
    } else if (peer->ss_family == AF_INET6) {
        inet_ntop(AF_INET6, &((struct sockaddr_in6 *)peer)->sin6_addr, out, (socklen_t)room);
    } else {
        snprintf(out, room, "-");
    }
}

// ----- Job and schedule runners ---------------------------------------------------------

// Asks the app to run the next due job ("job") or the due schedules
// ("schedule" with their state); gives the first field of what it answers
// as a wait in milliseconds and the rest in `rest` (when not NULL).
static int64_t web_jobs_step(const char *kind, const char *state, char **rest) {
    WebText text = {0};
    web_field_c(&text, kind);
    if (state != NULL) {
        web_field_c(&text, state);
    }
    // A run takes turns on the files it writes with requests and other
    // runs, as a request does.
    web_turn_begin();
    report_working("");
    String *answer = web_call(&text);
    report_working("");
    web_turn_end();
    free(text.bytes);
    if (answer == NULL) {
        return 1000;  // it panicked; the message is printed
    }
    const char *at = answer->bytes;
    const char *end = answer->bytes + answer->length;
    const char *bytes;
    size_t length;
    int64_t wait = 1000;
    if (web_read_field(&at, end, &bytes, &length)) {
        char *copy = web_copy(bytes, length);
        wait = web_number(copy);
        free(copy);
    }
    if (rest != NULL) {
        free(*rest);
        *rest = web_copy(at, (size_t)(end - at));
    }
    destrier_release(answer);
    return wait;
}

// Waits for `milliseconds` (at most a second, so that jobs queued by other
// processes in a shared database are seen), or until a job is queued here
// or the server stops.
static void web_jobs_pause(int64_t milliseconds, uint64_t seen) {
    if (milliseconds > 1000) {
        milliseconds = 1000;
    }
    struct timespec limit;
    clock_gettime(CLOCK_REALTIME, &limit);
    limit.tv_sec += milliseconds / 1000;
    limit.tv_nsec += (milliseconds % 1000) * 1000000;
    if (limit.tv_nsec >= 1000000000) {
        limit.tv_sec++;
        limit.tv_nsec -= 1000000000;
    }
    pthread_mutex_lock(&web_jobs_lock);
    web_jobs_idle++;
    while (!web_jobs_stopping && web_jobs_generation == seen) {
        if (pthread_cond_timedwait(&web_jobs_changed, &web_jobs_lock, &limit) != 0) {
            break;
        }
    }
    web_jobs_idle--;
    pthread_mutex_unlock(&web_jobs_lock);
}

static void *web_jobs_main(void *argument) {
    bool schedules = argument != NULL;
    serial_thread = true;
    prepare_thread_stack();
    char *state = schedules ? copy_text("") : NULL;
    for (;;) {
        pthread_mutex_lock(&web_jobs_lock);
        bool stopping = web_jobs_stopping;
        uint64_t seen = web_jobs_generation;
        pthread_mutex_unlock(&web_jobs_lock);
        if (stopping) {
            break;
        }
        int64_t wait = schedules ? web_jobs_step("schedule", state, &state)
                                 : web_jobs_step("job", NULL, NULL);
        if (wait >= 0 && !schedules) {
            web_jobs_pause(wait, seen);
        } else if (schedules) {
            web_jobs_pause(wait, seen);
        }
    }
    free(state);
    pthread_mutex_lock(&web_jobs_lock);
    web_jobs_running--;
    pthread_cond_broadcast(&web_jobs_changed);
    pthread_mutex_unlock(&web_jobs_lock);
    return NULL;
}

// Starts a runner. Called with web_jobs_lock held.
static void web_jobs_add_runner(bool schedules) {
    pthread_attr_t attributes;
    pthread_attr_init(&attributes);
    pthread_attr_setdetachstate(&attributes, PTHREAD_CREATE_DETACHED);
    pthread_attr_setstacksize(&attributes, (size_t)64 * 1024 * 1024);
    pthread_t thread;
    destrier_sharing_forever();
    if (pthread_create(&thread, &attributes, web_jobs_main, schedules ? (void *)1 : NULL) == 0) {
        web_jobs_running++;
        if (!schedules) {
            web_job_runners++;
        }
    }
    pthread_attr_destroy(&attributes);
}

// Starts what `app.serve` asked for: the schedule runner, and one job
// runner (more start as jobs come, see web_jobs_grow).
static void web_jobs_start(void) {
    pthread_mutex_lock(&web_jobs_lock);
    web_jobs_stopping = false;
    web_job_runners = 0;
    if (web_job_workers > 0) {
        web_jobs_add_runner(false);
    }
    if (web_job_schedules) {
        web_jobs_add_runner(true);
    }
    pthread_mutex_unlock(&web_jobs_lock);
}

// Stops the runners: each finishes the job it runs, for a while.
static bool web_jobs_stop(int seconds) {
    struct timespec limit;
    clock_gettime(CLOCK_REALTIME, &limit);
    limit.tv_sec += seconds;
    pthread_mutex_lock(&web_jobs_lock);
    web_jobs_stopping = true;
    pthread_cond_broadcast(&web_jobs_changed);
    while (web_jobs_running > 0) {
        if (pthread_cond_timedwait(&web_jobs_changed, &web_jobs_lock, &limit) != 0) {
            break;
        }
    }
    bool finished = web_jobs_running == 0;
    pthread_mutex_unlock(&web_jobs_lock);
    web_job_workers = 0;
    web_job_schedules = false;
    web_job_runners = 0;
    return finished;
}

// Serves until SIGINT or SIGTERM, then waits (a while) for the requests
// already started. Gives "" or why the server could not start.
String *destrier_server_run(String *host, int64_t port_word, String *certificate, String *key,
                          String *files, String *caches, String *sockets, int64_t body_limit_word,
                          Closure *answer, Adapter1 adapter, Closure *request,
                          Adapter1 request_adapter) {
    if (!is_small(port_word) || small_value(port_word) < 0 || small_value(port_word) > 65535) {
        return web_problem("the port must be between 0 and 65535");
    }
    int port = (int)small_value(port_word);
    if (!is_small(body_limit_word) || small_value(body_limit_word) < 0) {
        return web_problem("the body limit must be a number of bytes, 0 or more");
    }
    web_body_limit = (size_t)small_value(body_limit_word);
    pthread_mutex_lock(&web_running_lock);
    if (web_running) {
        pthread_mutex_unlock(&web_running_lock);
        return web_problem("a server is already running in this program");
    }
    web_running = true;
    pthread_mutex_unlock(&web_running_lock);

    String *problem = NULL;
    web_tls = NULL;
    if (certificate->length > 0) {
        char *error = NULL;
        web_tls = destrier_tls_server_new(certificate->bytes, key->bytes, &error);
        if (web_tls == NULL) {
            problem = web_problem("%s", error != NULL ? error : "cannot set up TLS");
            free(error);
        }
    }
    int bound_port = port;
    int listener = problem == NULL ? web_listen(host->bytes, port, &problem, &bound_port) : -1;
#ifdef DESTRIER_FRONTEND
    // Where the page's renderer asks for what it fetches: this server.
    if (problem == NULL) {
        const char *own = host->bytes;
        bool any = own[0] == '\0' || strcmp(own, "0.0.0.0") == 0 || strcmp(own, "::") == 0 ||
                   strcmp(own, "localhost") == 0;
        snprintf(web_base, sizeof web_base, "%s://%s%s%s:%d", web_tls != NULL ? "https" : "http",
                 any || strchr(own, ':') == NULL ? "" : "[", any ? "127.0.0.1" : own,
                 any || strchr(own, ':') == NULL ? "" : "]", bound_port);
    }
#endif
    if (problem == NULL && web_pipe(web_stop) != 0) {
        problem = web_problem("cannot listen: %s", strerror(errno));
    }
    if (problem == NULL && (web_pipe(web_ready_pipe) != 0 || !web_poller_open())) {
        problem = web_problem("cannot listen: %s", strerror(errno));
    }
    if (problem == NULL) {
        web_close_on_exec(web_ready_pipe[0]);
        web_close_on_exec(web_ready_pipe[1]);
        socket_blocking(web_ready_pipe[0], 0);
        socket_blocking(web_ready_pipe[1], 0);
        socket_blocking(listener, 0);
        if (!web_poller_watch(listener, WEB_TOKEN_LISTENER, true) ||
            !web_poller_watch(web_ready_pipe[0], WEB_TOKEN_READY, true)) {
            problem = web_problem("cannot listen: %s", strerror(errno));
        }
    }
    if (problem != NULL) {
        if (listener >= 0) {
            socket_close(listener);
        }
        for (int end = 0; end < 2; end++) {
            if (web_stop[end] >= 0) {
                web_pipe_close(web_stop[end]);
            }
            if (web_ready_pipe[end] >= 0) {
                web_pipe_close(web_ready_pipe[end]);
            }
            web_stop[end] = web_ready_pipe[end] = -1;
        }
        if (web_poller >= 0) {
            web_epoll_close_any(web_poller);
            web_poller = -1;
        }
        destrier_tls_server_end(web_tls);
        web_tls = NULL;
        pthread_mutex_lock(&web_running_lock);
        web_running = false;
        pthread_mutex_unlock(&web_running_lock);
        return problem;
    }
    web_close_on_exec(web_stop[0]);
    web_close_on_exec(web_stop[1]);
    web_answer = answer;
    web_adapter = adapter;
    web_request_answer = request;
    web_request_adapter = request_adapter;
    web_mounts = web_fields(files->bytes, (size_t)files->length);
    web_caches = web_fields(caches->bytes, (size_t)caches->length);
    web_sockets = web_fields(sockets->bytes, (size_t)sockets->length);

#ifdef DESTRIER_WINDOWS
    // Ctrl-C, Ctrl-Break and the console closing stop the server, and so
    // does its stop event.
    SetConsoleCtrlHandler(web_stop_console, TRUE);
    web_stop_event_start();
#else
    struct sigaction stop_action, old_interrupt, old_terminate, old_pipe;
    memset(&stop_action, 0, sizeof stop_action);
    stop_action.sa_handler = web_stop_signal;
    sigemptyset(&stop_action.sa_mask);
    sigaction(SIGINT, &stop_action, &old_interrupt);
    sigaction(SIGTERM, &stop_action, &old_terminate);
    struct sigaction ignore;
    memset(&ignore, 0, sizeof ignore);
    ignore.sa_handler = SIG_IGN;
    sigemptyset(&ignore.sa_mask);
    sigaction(SIGPIPE, &ignore, &old_pipe);
#endif

    fflush(stdout);
    reporting();
    fprintf(stderr, "server: listening on %s://%s:%d (Ctrl-C to stop)\n",
            web_tls != NULL ? "https" : "http", host->bytes[0] == '\0' ? "0.0.0.0" : host->bytes,
            bound_port);

    web_listener = listener;
    atomic_store(&web_closing, false);
    atomic_store(&web_leaving, false);
    web_least_workers = thread_count > 2 ? thread_count : 2;
    for (int index = 0; index < web_least_workers; index++) {
        web_add_worker();
    }
    web_jobs_start();
    // Deadlines are looked at every second, and stuck threads more often,
    // here, while this thread waits for the signal to stop.
    int64_t swept = now();
    for (;;) {
        struct pollfd watch = {web_stop[0], POLLIN, 0};
        int ready = poll(&watch, 1, WEB_STUCK_MILLISECONDS);
        if (ready < 0 && errno == EINTR) {
            continue;
        }
        if (ready != 0) {
            break;
        }
        web_look_at_workers();
        if (now() - swept >= 1000000000LL) {
            swept = now();
            web_sweep(WEB_WANT_TIME, false);
#ifdef DESTRIER_FRONTEND
            web_renderers_rest();
#endif
        }
    }
    fprintf(stderr, "server: stopping\n");
    // Job runners finish the job they run (for a while) and stop.
    web_jobs_stop(WEB_DRAIN_SECONDS);
    // The listener stops being watched; it is closed once the threads that
    // could still be taking a connection from it are done.
    pthread_mutex_lock(&web_lock);
    atomic_store(&web_closing, true);
    web_poller_forget(listener);
    pthread_mutex_unlock(&web_lock);
    // Quiet connections close (websockets hear "going away"); the requests
    // already started finish, for a while.
    web_sweep(WEB_WANT_STOP, true);
    struct timespec limit;
    clock_gettime(CLOCK_REALTIME, &limit);
    limit.tv_sec += WEB_DRAIN_SECONDS;
    pthread_mutex_lock(&web_lock);
    while (web_active > 0) {
        if (pthread_cond_timedwait(&web_changed, &web_lock, &limit) != 0) {
            break;
        }
    }
    bool finished = web_active == 0;
    pthread_mutex_unlock(&web_lock);
    if (finished) {
        // The threads end within a second (their wait on the poller).
        atomic_store(&web_leaving, true);
        clock_gettime(CLOCK_REALTIME, &limit);
        limit.tv_sec += 3;
        pthread_mutex_lock(&web_lock);
        while (web_workers > 0) {
            if (pthread_cond_timedwait(&web_changed, &web_lock, &limit) != 0) {
                break;
            }
        }
        finished = web_workers == 0;
        pthread_mutex_unlock(&web_lock);
    }

    socket_close(listener);
    web_listener = -1;
#ifdef DESTRIER_WINDOWS
    SetConsoleCtrlHandler(web_stop_console, FALSE);
#else
    sigaction(SIGINT, &old_interrupt, NULL);
    sigaction(SIGTERM, &old_terminate, NULL);
    sigaction(SIGPIPE, &old_pipe, NULL);
#endif
    if (finished) {
        // Threads that did not finish still use these.
        web_pipe_close(web_stop[0]);
        web_pipe_close(web_stop[1]);
        web_stop[0] = web_stop[1] = -1;
        web_pipe_close(web_ready_pipe[0]);
        web_pipe_close(web_ready_pipe[1]);
        web_ready_pipe[0] = web_ready_pipe[1] = -1;
        web_epoll_close_any(web_poller);
        web_poller = -1;
        destrier_tls_server_end(web_tls);
        web_tls = NULL;
        web_fields_free(&web_mounts);
        web_fields_free(&web_caches);
        web_fields_free(&web_sockets);
        pthread_mutex_lock(&web_running_lock);
        web_running = false;
        pthread_mutex_unlock(&web_running_lock);
    }
    fflush(stdout);
    return string_from_c("");
}
