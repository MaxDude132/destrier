// A small load generator for the web server benchmark (benchmarks/server/run.py).
//
//     load http HOST PORT CONNECTIONS SECONDS METHOD PATH [BODY_FILE [CONTENT_TYPE]]
//     load websocket HOST PORT CONNECTIONS SECONDS PATH MESSAGE_BYTES
//
// Opens CONNECTIONS keep-alive connections, each sending its next request
// (or websocket message) as soon as the answer to the last one is in, for
// SECONDS. `{n}` in PATH becomes 1 to 1000, in turn. Prints one line:
// requests per second, then the 50th, 90th, 99th percentile and largest
// latency in milliseconds, then the number of errors.
//
// It runs on half the cores with epoll (LOAD_THREADS=n to choose), leaving
// the others to the server; Linux only. It checks the status of each
// answer (2xx counts as a success) but not its body.

#define _GNU_SOURCE
#include <errno.h>
#include <netdb.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <pthread.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

typedef struct {
    int socket;
    int64_t sent_at;
    // The request (or frame) being sent, and how much of it went out.
    char *out;
    size_t out_length, out_sent;
    // What has come back so far.
    char *in;
    size_t in_length, in_capacity;
    bool upgraded;
} Connection;

typedef struct {
    int first, count;
    int64_t *latencies;
    size_t latency_count, latency_capacity;
    int64_t errors;
} Worker;

static const char *host, *port, *method, *path, *content_type = "application/octet-stream";
static char *body = NULL;
static size_t body_length = 0, message_bytes = 0;
static bool websocket = false;
static int64_t deadline;
static int64_t counter = 0;

static int64_t now(void) {
    struct timespec moment;
    clock_gettime(CLOCK_MONOTONIC, &moment);
    return (int64_t)moment.tv_sec * 1000000000 + moment.tv_nsec;
}

static void *grow(void *bytes, size_t size) {
    void *grown = realloc(bytes, size);
    if (grown == NULL) {
        fprintf(stderr, "load: out of memory\n");
        exit(1);
    }
    return grown;
}

static int open_connection(void) {
    struct addrinfo hints = {0}, *found;
    hints.ai_socktype = SOCK_STREAM;
    if (getaddrinfo(host, port, &hints, &found) != 0) {
        return -1;
    }
    int handle = socket(found->ai_family, SOCK_STREAM, 0);
    if (handle >= 0 && connect(handle, found->ai_addr, found->ai_addrlen) != 0) {
        close(handle);
        handle = -1;
    }
    freeaddrinfo(found);
    if (handle >= 0) {
        int yes = 1;
        setsockopt(handle, IPPROTO_TCP, TCP_NODELAY, &yes, sizeof yes);
    }
    return handle;
}

static void set_out(Connection *connection, char *bytes, size_t length) {
    free(connection->out);
    connection->out = bytes;
    connection->out_length = length;
    connection->out_sent = 0;
}

static void next_request(Connection *connection) {
    int64_t number = __atomic_fetch_add(&counter, 1, __ATOMIC_RELAXED) % 1000 + 1;
    char target[1024];
    const char *mark = strstr(path, "{n}");
    if (mark == NULL) {
        snprintf(target, sizeof target, "%s", path);
    } else {
        snprintf(target, sizeof target, "%.*s%lld%s", (int)(mark - path), path,
                 (long long)number, mark + 3);
    }
    char head[2048];
    int head_length;
    if (body != NULL) {
        head_length = snprintf(head, sizeof head,
                               "%s %s HTTP/1.1\r\nhost: %s\r\ncontent-type: %s\r\n"
                               "content-length: %zu\r\n\r\n",
                               method, target, host, content_type, body_length);
    } else {
        head_length = snprintf(head, sizeof head, "%s %s HTTP/1.1\r\nhost: %s\r\n\r\n", method,
                               target, host);
    }
    char *request = grow(NULL, (size_t)head_length + body_length);
    memcpy(request, head, (size_t)head_length);
    if (body != NULL) {
        memcpy(request + head_length, body, body_length);
    }
    set_out(connection, request, (size_t)head_length + body_length);
}

static void next_frame(Connection *connection) {
    // A masked text frame of `message_bytes` letters.
    size_t header = message_bytes < 126 ? 2 : message_bytes < 65536 ? 4 : 10;
    char *frame = grow(NULL, header + 4 + message_bytes);
    frame[0] = (char)0x81;
    if (message_bytes < 126) {
        frame[1] = (char)(0x80 | message_bytes);
    } else if (message_bytes < 65536) {
        frame[1] = (char)(0x80 | 126);
        frame[2] = (char)(message_bytes >> 8);
        frame[3] = (char)message_bytes;
    } else {
        frame[1] = (char)(0x80 | 127);
        for (int index = 0; index < 8; index++) {
            frame[2 + index] = (char)((uint64_t)message_bytes >> (56 - 8 * index));
        }
    }
    unsigned char mask[4] = {0x12, 0x34, 0x56, 0x78};
    memcpy(frame + header, mask, 4);
    for (size_t index = 0; index < message_bytes; index++) {
        frame[header + 4 + index] = (char)(('a' + index % 26) ^ mask[index % 4]);
    }
    set_out(connection, frame, header + 4 + message_bytes);
}

static void upgrade_request(Connection *connection) {
    char request[1024];
    int length = snprintf(request, sizeof request,
                          "GET %s HTTP/1.1\r\nhost: %s\r\nupgrade: websocket\r\n"
                          "connection: Upgrade\r\nsec-websocket-key: dGhlIHNhbXBsZSBub25jZQ==\r\n"
                          "sec-websocket-version: 13\r\n\r\n",
                          path, host);
    set_out(connection, strndup(request, (size_t)length), (size_t)length);
}

// How long the answer at the start of `in` is, once it is all there; 0 until then.
static size_t http_answer_length(Connection *connection, int *status) {
    char *end = memmem(connection->in, connection->in_length, "\r\n\r\n", 4);
    if (end == NULL) {
        return 0;
    }
    size_t head = (size_t)(end - connection->in) + 4;
    *status = connection->in_length > 12 ? atoi(connection->in + 9) : 0;
    size_t length = 0;
    for (char *line = connection->in; line < end; line = strstr(line, "\r\n") + 2) {
        if (strncasecmp(line, "content-length:", 15) == 0) {
            length = strtoull(line + 15, NULL, 10);
        }
        if (strncasecmp(line, "transfer-encoding:", 18) == 0) {
            fprintf(stderr, "load: chunked answers are not supported\n");
            exit(1);
        }
    }
    if (*status == 101 || *status == 204 || *status == 304) {
        length = 0;
    }
    return connection->in_length >= head + length ? head + length : 0;
}

static size_t frame_length(Connection *connection) {
    unsigned char *in = (unsigned char *)connection->in;
    if (connection->in_length < 2) {
        return 0;
    }
    size_t length = in[1] & 0x7f, header = 2;
    if (length == 126) {
        if (connection->in_length < 4) {
            return 0;
        }
        length = ((size_t)in[2] << 8) | in[3];
        header = 4;
    } else if (length == 127) {
        if (connection->in_length < 10) {
            return 0;
        }
        length = 0;
        for (int index = 0; index < 8; index++) {
            length = (length << 8) | in[2 + index];
        }
        header = 10;
    }
    return connection->in_length >= header + length ? header + length : 0;
}

static void record(Worker *worker, int64_t latency) {
    if (worker->latency_count == worker->latency_capacity) {
        worker->latency_capacity = worker->latency_capacity == 0 ? 65536 : worker->latency_capacity * 2;
        worker->latencies = grow(worker->latencies, worker->latency_capacity * sizeof(int64_t));
    }
    worker->latencies[worker->latency_count++] = latency;
}

static void begin(Connection *connection) {
    if (websocket && !connection->upgraded) {
        upgrade_request(connection);
    } else if (websocket) {
        next_frame(connection);
    } else {
        next_request(connection);
    }
    connection->sent_at = now();
}

static bool send_some(Connection *connection) {
    while (connection->out_sent < connection->out_length) {
        ssize_t sent = send(connection->socket, connection->out + connection->out_sent,
                            connection->out_length - connection->out_sent, MSG_NOSIGNAL | MSG_DONTWAIT);
        if (sent < 0) {
            return errno == EAGAIN || errno == EWOULDBLOCK;
        }
        connection->out_sent += (size_t)sent;
    }
    return true;
}

static void *work(void *argument) {
    Worker *worker = argument;
    int poller = epoll_create1(0);
    Connection *connections = calloc((size_t)worker->count, sizeof(Connection));
    for (int index = 0; index < worker->count; index++) {
        Connection *connection = &connections[index];
        connection->socket = open_connection();
        if (connection->socket < 0) {
            fprintf(stderr, "load: cannot connect: %s\n", strerror(errno));
            exit(1);
        }
        struct epoll_event event = {EPOLLIN | EPOLLOUT, {.ptr = connection}};
        epoll_ctl(poller, EPOLL_CTL_ADD, connection->socket, &event);
        begin(connection);
    }
    struct epoll_event events[256];
    while (now() < deadline) {
        int ready = epoll_wait(poller, events, 256, 100);
        for (int index = 0; index < ready; index++) {
            Connection *connection = events[index].data.ptr;
            if (events[index].events & EPOLLOUT) {
                if (!send_some(connection)) {
                    worker->errors++;
                    deadline = 0;
                }
            }
            if (!(events[index].events & (EPOLLIN | EPOLLHUP | EPOLLERR))) {
                continue;
            }
            for (;;) {
                if (connection->in_capacity - connection->in_length < 65536) {
                    connection->in_capacity = connection->in_capacity * 2 + 65536;
                    connection->in = grow(connection->in, connection->in_capacity);
                }
                ssize_t received = recv(connection->socket, connection->in + connection->in_length,
                                        connection->in_capacity - connection->in_length, MSG_DONTWAIT);
                if (received == 0 || (received < 0 && errno != EAGAIN && errno != EWOULDBLOCK)) {
                    fprintf(stderr, "load: the server closed a connection\n");
                    exit(1);
                }
                if (received < 0) {
                    break;
                }
                connection->in_length += (size_t)received;
            }
            for (;;) {
                int status = 0;
                size_t length = websocket && connection->upgraded ? frame_length(connection)
                                                                   : http_answer_length(connection, &status);
                if (length == 0) {
                    break;
                }
                memmove(connection->in, connection->in + length, connection->in_length - length);
                connection->in_length -= length;
                if (websocket && !connection->upgraded) {
                    if (status != 101) {
                        fprintf(stderr, "load: the websocket upgrade got %d\n", status);
                        exit(1);
                    }
                    connection->upgraded = true;
                } else {
                    if (!websocket && (status < 200 || status > 299)) {
                        worker->errors++;
                    }
                    record(worker, now() - connection->sent_at);
                }
                begin(connection);
                if (!send_some(connection)) {
                    worker->errors++;
                }
            }
        }
    }
    for (int index = 0; index < worker->count; index++) {
        close(connections[index].socket);
    }
    close(poller);
    return NULL;
}

static int compare(const void *left, const void *right) {
    int64_t a = *(const int64_t *)left, b = *(const int64_t *)right;
    return (a > b) - (a < b);
}

int main(int count, char **arguments) {
    if (count < 7) {
        fprintf(stderr, "usage: load http|websocket HOST PORT CONNECTIONS SECONDS ...\n");
        return 2;
    }
    websocket = strcmp(arguments[1], "websocket") == 0;
    host = arguments[2];
    port = arguments[3];
    int connections = atoi(arguments[4]);
    double seconds = atof(arguments[5]);
    if (websocket) {
        path = arguments[6];
        message_bytes = count > 7 ? (size_t)atoll(arguments[7]) : 32;
    } else {
        method = arguments[6];
        path = count > 7 ? arguments[7] : "/";
        if (count > 8) {
            FILE *file = fopen(arguments[8], "rb");
            if (file == NULL) {
                fprintf(stderr, "load: cannot read %s\n", arguments[8]);
                return 1;
            }
            fseek(file, 0, SEEK_END);
            body_length = (size_t)ftell(file);
            fseek(file, 0, SEEK_SET);
            body = grow(NULL, body_length + 1);
            if (fread(body, 1, body_length, file) != body_length) {
                return 1;
            }
            fclose(file);
        }
        if (count > 9) {
            content_type = arguments[9];
        }
    }
    const char *wanted = getenv("LOAD_THREADS");
    long cores = sysconf(_SC_NPROCESSORS_ONLN);
    int threads = wanted != NULL && atoi(wanted) > 0 ? atoi(wanted) : cores > 2 ? (int)(cores / 2) : 1;
    if (threads > connections) {
        threads = connections;
    }
    Worker *workers = calloc((size_t)threads, sizeof(Worker));
    pthread_t *handles = calloc((size_t)threads, sizeof(pthread_t));
    int64_t started = now();
    deadline = started + (int64_t)(seconds * 1e9);
    for (int index = 0, first = 0; index < threads; index++) {
        workers[index].first = first;
        workers[index].count = connections / threads + (index < connections % threads ? 1 : 0);
        first += workers[index].count;
        pthread_create(&handles[index], NULL, work, &workers[index]);
    }
    size_t total = 0;
    int64_t errors = 0;
    for (int index = 0; index < threads; index++) {
        pthread_join(handles[index], NULL);
        total += workers[index].latency_count;
        errors += workers[index].errors;
    }
    double elapsed = (double)(now() - started) / 1e9;
    int64_t *all = grow(NULL, (total + 1) * sizeof(int64_t));
    size_t at = 0;
    for (int index = 0; index < threads; index++) {
        memcpy(all + at, workers[index].latencies, workers[index].latency_count * sizeof(int64_t));
        at += workers[index].latency_count;
    }
    qsort(all, total, sizeof(int64_t), compare);
    double p50 = total ? (double)all[total * 50 / 100] / 1e6 : 0;
    double p90 = total ? (double)all[total * 90 / 100] / 1e6 : 0;
    double p99 = total ? (double)all[total * 99 / 100] / 1e6 : 0;
    double most = total ? (double)all[total - 1] / 1e6 : 0;
    printf("%.0f %.3f %.3f %.3f %.3f %lld\n", (double)total / elapsed, p50, p90, p99, most,
           (long long)errors);
    return 0;
}
