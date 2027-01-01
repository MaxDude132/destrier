// Coverage and the debugger.
// Part of the runtime of every program: see runtime.c.

// ----- Probes: coverage and the debugger -------------------------------------
//
// `dst coverage` and `dst debug` compile a probe before each line of code of
// the program's own files (src/probes.rs). The compiler defines
// `destrier_probe_mode` (0 none, 1 coverage, 2 debug), `destrier_probe_count`,
// the number of lines of code, and `destrier_coverage_counts`, a counter per
// line. Every native program defines all three, probes or not
// (src/codegen/probes.rs): weak references would do for ELF, where an
// undefined weak symbol is null, but the macOS linker refuses them.

#if !defined(DESTRIER_WEB)
#ifndef DESTRIER_WINDOWS
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <sys/socket.h>
#include <sys/un.h>
#endif

extern const int32_t destrier_probe_mode;
extern const int64_t destrier_probe_count;
extern int64_t destrier_coverage_counts[];

// Writes the counters, one line each, to DESTRIER_COVERAGE_FILE, at exit
// (a failure, a panic and `exit` included: all leave through `exit`).
static void write_coverage(void) {
    const char *path = getenv("DESTRIER_COVERAGE_FILE");
    if (path == NULL || destrier_probe_mode != 1) {
        return;
    }
    FILE *file = fopen(path, "w");
    if (file == NULL) {
        return;
    }
    for (int64_t line = 0; line < destrier_probe_count; line++) {
        fprintf(file, "%" PRId64 "\n",
                atomic_load_explicit((_Atomic int64_t *)&destrier_coverage_counts[line],
                                     memory_order_relaxed));
    }
    fclose(file);
}

// The debugger (`dst debug`) listens on the Unix socket DESTRIER_DEBUG names.
// It sends lines of commands:
//   break 3 17 40     the lines (probe numbers) to stop at, replacing the last
//   run               start (sent once, after the first breakpoints)
//   continue | next | in | out    go on, after a stop
//   skip              go on as before the stop, a step under way included
//   pause             stop at the next line any thread reaches
// and the program answers each stop with
//   stop <reason> <thread>
//   frame <line>      the stack, innermost first
//   var <depth>\t<kind>\t<name>\t<type>\t<text>    the bindings of the innermost
//                     frame, each followed by what is in it, a level deeper
//   end
// Texts escape `\`, tabs and line breaks. One thread stops at a time; the
// others wait at their next line until it goes on.

typedef struct DebugFrame {
    uintptr_t address;
    int64_t line;
} DebugFrame;

typedef struct DebugStack {
    DebugFrame *frames;
    int64_t count;
    int64_t capacity;
    int64_t thread;
} DebugStack;

enum { DEBUG_RUN, DEBUG_NEXT, DEBUG_IN, DEBUG_OUT, DEBUG_SKIP };

static int debug_socket = -1;
// Commands are read with `read`, not stdio: `exit` locks every stdio
// stream to flush it, and the listener blocks reading for good.
static char debug_buffer[1 << 16];
static size_t debug_buffered = 0;

// Reads the next line from the debugger into `line` (without its line
// break). Returns false when the debugger is gone.
static bool debug_read_line(char *line, size_t size) {
    for (;;) {
        char *end = memchr(debug_buffer, '\n', debug_buffered);
        if (end != NULL) {
            size_t length = (size_t)(end - debug_buffer);
            size_t kept = length < size - 1 ? length : size - 1;
            memcpy(line, debug_buffer, kept);
            line[kept] = '\0';
            if (kept > 0 && line[kept - 1] == '\r') {
                line[kept - 1] = '\0';
            }
            debug_buffered -= length + 1;
            memmove(debug_buffer, end + 1, debug_buffered);
            return true;
        }
        if (debug_buffered == sizeof debug_buffer) {
            debug_buffered = 0;
        }
        ssize_t got = recv(debug_socket, debug_buffer + debug_buffered,
                           sizeof debug_buffer - debug_buffered, 0);
        if (got < 0 && errno == EINTR) {
            continue;
        }
        if (got <= 0) {
            return false;
        }
        debug_buffered += (size_t)got;
    }
}
static pthread_mutex_t debug_lock = PTHREAD_MUTEX_INITIALIZER;
static _Atomic bool *debug_breakpoints = NULL;
static int debug_step = DEBUG_RUN;
static int64_t debug_step_depth = 0;
static int64_t debug_step_thread = 0;
static _Atomic bool debug_pause_wanted = false;
static _Atomic int64_t debug_threads = 0;
static _Thread_local DebugStack debug_stack;
// Set while a stop shows its bindings: `to_string` methods run then, and
// their lines do not stop.
static _Thread_local bool debug_showing = false;

static void debug_send(const char *text) {
    size_t length = strlen(text);
    while (length > 0 && debug_socket >= 0) {
        ssize_t written = send(debug_socket, text, length, MSG_NOSIGNAL);
        if (written <= 0) {
            if (written < 0 && errno == EINTR) {
                continue;
            }
            return;
        }
        text += written;
        length -= (size_t)written;
    }
}

// Sets the lines to stop at from a `break` line.
static void debug_set_breakpoints(const char *command) {
    for (int64_t line = 0; line < destrier_probe_count; line++) {
        atomic_store_explicit(&debug_breakpoints[line], false, memory_order_relaxed);
    }
    const char *cursor = command + 5;
    while (*cursor != '\0' && *cursor != '\n') {
        char *end;
        long long line = strtoll(cursor, &end, 10);
        if (end == cursor) {
            break;
        }
        if (line >= 0 && line < destrier_probe_count) {
            atomic_store_explicit(&debug_breakpoints[line], true, memory_order_relaxed);
        }
        cursor = end;
    }
}

// The command that lets a stopped thread go on, from the listener.
static pthread_mutex_t debug_resume_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t debug_resumed = PTHREAD_COND_INITIALIZER;
static int debug_resume = -1;

// Reads the debugger's commands while the program runs: breakpoints and
// `pause` take effect at once, the others go to the stopped thread.
static void *debug_listener(void *argument) {
    (void)argument;
    char buffer[1 << 16];
    while (debug_read_line(buffer, sizeof buffer)) {
        int resume = -1;
        if (strcmp(buffer, "pause") == 0) {
            atomic_store(&debug_pause_wanted, true);
        } else if (strncmp(buffer, "break", 5) == 0) {
            debug_set_breakpoints(buffer);
        } else if (strcmp(buffer, "continue") == 0) {
            resume = DEBUG_RUN;
        } else if (strcmp(buffer, "next") == 0) {
            resume = DEBUG_NEXT;
        } else if (strcmp(buffer, "in") == 0) {
            resume = DEBUG_IN;
        } else if (strcmp(buffer, "out") == 0) {
            resume = DEBUG_OUT;
        } else if (strcmp(buffer, "skip") == 0) {
            resume = DEBUG_SKIP;
        }
        if (resume >= 0) {
            pthread_mutex_lock(&debug_resume_lock);
            debug_resume = resume;
            pthread_cond_signal(&debug_resumed);
            pthread_mutex_unlock(&debug_resume_lock);
        }
    }
    // The debugger is gone: stop the program.
    fflush(stdout);
    _exit(0);
    return NULL;
}

// Connects to the debugger and waits for `run`. Without DESTRIER_DEBUG, or
// in a program without probes, does nothing.
static void start_debugger(void) {
    const char *path = getenv("DESTRIER_DEBUG");
    if (path == NULL || destrier_probe_mode != 2) {
        return;
    }
    // `tcp:<port>`: the debugger on this computer's loopback address (as on
    // Windows), else the path of a Unix socket.
    int connection;
    bool reached;
    if (strncmp(path, "tcp:", 4) == 0) {
        connection = socket(AF_INET, SOCK_STREAM, 0);
        struct sockaddr_in address;
        memset(&address, 0, sizeof address);
        address.sin_family = AF_INET;
        address.sin_port = htons((uint16_t)atoi(path + 4));
        address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        reached = connection >= 0 &&
                  connect(connection, (struct sockaddr *)&address, sizeof address) == 0;
        int yes = 1;
        setsockopt(connection, IPPROTO_TCP, TCP_NODELAY, &yes, sizeof yes);
    } else {
        connection = socket(AF_UNIX, SOCK_STREAM, 0);
        struct sockaddr_un address;
        memset(&address, 0, sizeof address);
        address.sun_family = AF_UNIX;
        strncpy(address.sun_path, path, sizeof address.sun_path - 1);
        reached = connection >= 0 &&
                  connect(connection, (struct sockaddr *)&address, sizeof address) == 0;
    }
    if (!reached) {
        fprintf(stderr, "error: cannot reach the debugger at %s\n", path);
        exit(1);
    }
    debug_socket = connection;
    debug_breakpoints = calloc((size_t)destrier_probe_count + 1, sizeof(_Atomic bool));
    char buffer[1 << 16];
    bool running = false;
    while (!running && debug_read_line(buffer, sizeof buffer)) {
        if (strncmp(buffer, "break", 5) == 0) {
            debug_set_breakpoints(buffer);
        } else if (strcmp(buffer, "run") == 0) {
            running = true;
        } else if (strcmp(buffer, "pause") == 0) {
            atomic_store(&debug_pause_wanted, true);
        }
    }
    if (!running) {
        exit(0);
    }
    pthread_t listener;
    destrier_sharing_forever();
    pthread_create(&listener, NULL, debug_listener, NULL);
    pthread_detach(listener);
}

// Sends `text` with `\`, tabs and line breaks escaped.
static void debug_send_escaped(const char *text, int64_t length) {
    char chunk[512];
    size_t used = 0;
    for (int64_t index = 0; index < length; index++) {
        char byte = text[index];
        const char *escaped = NULL;
        if (byte == '\\') {
            escaped = "\\\\";
        } else if (byte == '\t') {
            escaped = "\\t";
        } else if (byte == '\n') {
            escaped = "\\n";
        } else if (byte == '\r') {
            escaped = "\\r";
        }
        if (used + 3 > sizeof chunk) {
            chunk[used] = '\0';
            debug_send(chunk);
            used = 0;
        }
        if (escaped != NULL) {
            chunk[used++] = escaped[0];
            chunk[used++] = escaped[1];
        } else {
            chunk[used++] = byte;
        }
    }
    chunk[used] = '\0';
    debug_send(chunk);
}

// Before each line of code. `frame` is the address of the calling function's
// frame: the stack grows down, so a frame above the last one seen means the
// functions below it have returned. Answers true when the program stops
// here: the probe then sends the bindings and calls `destrier_debug_wait`,
// which unlocks.
bool destrier_debug_probe(int64_t line, void *frame) {
    if (debug_socket < 0 || debug_showing) {
        return false;
    }
    DebugStack *stack = &debug_stack;
    if (stack->thread == 0) {
        stack->thread = atomic_fetch_add(&debug_threads, 1) + 1;
    }
    uintptr_t address = (uintptr_t)frame;
    while (stack->count > 0 && stack->frames[stack->count - 1].address < address) {
        stack->count--;
    }
    if (stack->count > 0 && stack->frames[stack->count - 1].address == address) {
        stack->frames[stack->count - 1].line = line;
    } else {
        if (stack->count == stack->capacity) {
            stack->capacity = stack->capacity == 0 ? 64 : stack->capacity * 2;
            stack->frames = realloc(stack->frames, (size_t)stack->capacity * sizeof(DebugFrame));
        }
        stack->frames[stack->count++] = (DebugFrame){address, line};
    }
    pthread_mutex_lock(&debug_lock);
    const char *reason = NULL;
    bool same_thread = debug_step_thread == stack->thread;
    if (atomic_exchange(&debug_pause_wanted, false)) {
        reason = "pause";
    } else if (debug_step == DEBUG_IN) {
        reason = "step";
    } else if (debug_step == DEBUG_NEXT && same_thread && stack->count <= debug_step_depth) {
        reason = "step";
    } else if (debug_step == DEBUG_OUT && same_thread && stack->count < debug_step_depth) {
        reason = "step";
    } else if (line >= 0 && line < destrier_probe_count &&
               atomic_load_explicit(&debug_breakpoints[line], memory_order_relaxed)) {
        reason = "breakpoint";
    }
    if (reason == NULL) {
        pthread_mutex_unlock(&debug_lock);
        return false;
    }
    fflush(stdout);
    fflush(stderr);
    debug_showing = true;
    char header[128];
    snprintf(header, sizeof header, "stop %s %" PRId64 "\n", reason, stack->thread);
    debug_send(header);
    for (int64_t index = stack->count - 1; index >= 0; index--) {
        snprintf(header, sizeof header, "frame %" PRId64 "\n", stack->frames[index].line);
        debug_send(header);
    }
    return true;
}

// A binding of the frame stopped in, and what is in it: at most
// DEBUG_DEPTH levels down, DEBUG_ITEMS items of a list, set or map, and
// DEBUG_VALUES values for all of a binding.
enum { DEBUG_DEPTH = 8, DEBUG_ITEMS = 100, DEBUG_VALUES = 5000 };

static _Thread_local int64_t debug_depth = 0;
static _Thread_local int64_t debug_values = 0;

static void debug_send_value(int32_t kind, const char *name, const char *type) {
    char start[64];
    snprintf(start, sizeof start, "var %" PRId64 "\t%c\t", debug_depth, (char)kind);
    debug_send(start);
    debug_send_escaped(name, (int64_t)strlen(name));
    debug_send("\t");
    debug_send_escaped(type, (int64_t)strlen(type));
    debug_send("\t");
}

// Says that a value holds more than what was sent.
static void debug_cut(void) {
    debug_send_value('.', "", "");
    debug_send("\n");
}

// Tells the debugger of a value: `kind` says what it is (see `Kind` in
// src/debug.rs), and `text` (a String the call takes) is NULL for a value
// shown by what is in it, or that has no text, such as a function.
void destrier_debug_value(int32_t kind, const char *name, const char *type, String *text) {
    if (debug_depth == 0) {
        debug_values = 0;
    }
    debug_values++;
    debug_send_value(kind, name, type);
    if (text != NULL) {
        debug_send_escaped(text->bytes, text->length);
        destrier_release(text);
    }
    debug_send("\n");
}

// The same for a value with others in it: whether to go on with those, then
// to call `destrier_debug_close`.
bool destrier_debug_open(int32_t kind, const char *name, const char *type, String *text) {
    destrier_debug_value(kind, name, type, text);
    bool inside = debug_depth < DEBUG_DEPTH && debug_values < DEBUG_VALUES;
    debug_depth++;
    if (!inside) {
        debug_cut();
        debug_depth--;
    }
    return inside;
}

void destrier_debug_close(void) {
    debug_depth--;
}

// Tells the debugger of the value in `slot`, of a type of its own when
// `type` is NULL.
typedef void (*DebugFunction)(void *slot, const char *name, const char *type);

// A list, a set or a map: its length, then its first items.
static bool debug_open_items(int32_t kind, const char *name, const char *type, int64_t length) {
    char text[32];
    int size = snprintf(text, sizeof text, "%" PRId64, length);
    return destrier_debug_open(kind, name, type, destrier_string_new(text, size));
}

static void debug_more(int64_t length) {
    if (length > DEBUG_ITEMS) {
        debug_cut();
    }
    destrier_debug_close();
}

void destrier_debug_list(List *list, const char *name, const char *type, DebugFunction item) {
    if (!debug_open_items('l', name, type, list->length)) {
        return;
    }
    for (int64_t index = 0; index < list->length && index < DEBUG_ITEMS; index++) {
        char place[32];
        snprintf(place, sizeof place, "[%" PRId64 "]", index);
        item(list->data + index * list->element->size, place, NULL);
    }
    debug_more(list->length);
}

static void debug_entries(const Map *map, const MapNode *node, int64_t *index,
                          TextFunction key_text, DebugFunction key, DebugFunction value) {
    if (node == NULL || *index >= DEBUG_ITEMS) {
        return;
    }
    debug_entries(map, node->left, index, key_text, key, value);
    if (*index >= DEBUG_ITEMS) {
        return;
    }
    if (value == NULL || key_text == NULL) {
        char place[32];
        snprintf(place, sizeof place, "[%" PRId64 "]", *index);
        key((void *)node->entry, place, NULL);
    }
    if (value != NULL) {
        Buffer place = {0};
        buffer_add(&place, "[", 1);
        if (key_text != NULL) {
            buffer_add_text(&place, key_text((void *)node->entry));
        } else {
            char number[32];
            buffer_add(&place, number,
                       snprintf(number, sizeof number, "value %" PRId64, *index));
        }
        buffer_add(&place, "]", 1);
        String *named = buffer_finish(&place);
        value((void *)(node->entry + value_offset(map->key_type)), named->bytes, NULL);
        destrier_release(named);
    }
    (*index)++;
    debug_entries(map, node->right, index, key_text, key, value);
}

// A map, or a set without a `value`.
void destrier_debug_map(Map *map, const char *name, const char *type, TextFunction key_text,
                        DebugFunction key, DebugFunction value) {
    int64_t length = destrier_map_length(map);
    if (!debug_open_items(value != NULL ? 'm' : 's', name, type, length)) {
        return;
    }
    int64_t index = 0;
    debug_entries(map, map->root, &index, key_text, key, value);
    debug_more(length);
}

// Waits for the debugger to let the stopped thread go on.
void destrier_debug_wait(void) {
    debug_send("end\n");
    DebugStack *stack = &debug_stack;
    pthread_mutex_lock(&debug_resume_lock);
    while (debug_resume < 0) {
        pthread_cond_wait(&debug_resumed, &debug_resume_lock);
    }
    int resume = debug_resume;
    debug_resume = -1;
    pthread_mutex_unlock(&debug_resume_lock);
    if (resume != DEBUG_SKIP) {
        debug_step = resume;
        debug_step_depth = stack->count;
        debug_step_thread = stack->thread;
    }
    debug_showing = false;
    pthread_mutex_unlock(&debug_lock);
}
#endif

int32_t destrier_main(void (*script)(void), int32_t argument_count, char **arguments) {
    program_argument_count = argument_count;
    program_arguments = arguments;
    script_function = script;
#ifdef DESTRIER_WINDOWS
    // Before any other `atexit`: see win32.h.
    atexit(destrier_win_leave);
    // Lines end in `\n` as written, as on other systems, not `\r\n`; and
    // text is UTF-8 on the console.
    _setmode(_fileno(stdout), 0x8000 /* _O_BINARY */);
    _setmode(_fileno(stderr), 0x8000);
    _setmode(_fileno(stdin), 0x8000);
    SetConsoleOutputCP(65001);
#endif
#if !defined(DESTRIER_WEB)
    int adding = admin_command(argument_count, arguments);
    if (adding > 0) {
        return adding;
    }
    if (adding == 0) {
        script_function = admin_script;
    }
#endif
#ifdef DESTRIER_WINDOWS
    destrier_win_sockets_start();
    // Files read and written as they are: no `\r\n` for `\n`.
    _fmode = _O_BINARY;
#endif
    track_peak = getenv("DESTRIER_STATS") != NULL;
    atexit(remove_temporaries);
#if !defined(DESTRIER_WEB)
    if (destrier_probe_mode == 1) {
        atexit(write_coverage);
    }
    start_debugger();
#endif
    prepare_thread_stack();
    catch_stack_overflow();
    pthread_attr_t attributes;
    pthread_attr_init(&attributes);
    pthread_attr_setstacksize(&attributes, (size_t)256 * 1024 * 1024);
    pthread_t thread;
#if defined(__APPLE__) && !defined(DESTRIER_WEB)
    main_jobs_served = true;
#endif
    if (pthread_create(&thread, &attributes, script_main, NULL) == 0) {
#if defined(__APPLE__) && !defined(DESTRIER_WEB)
        serve_main_jobs();
#endif
        pthread_join(thread, NULL);
    } else {
#if defined(__APPLE__) && !defined(DESTRIER_WEB)
        main_jobs_served = false;
#endif
        script();
    }
    pthread_attr_destroy(&attributes);
#ifdef DESTRIER_WINDOWS
    // Through `exit`, so a thread already leaving keeps its code.
    exit(destrier_finish());
#else
    return destrier_finish();
#endif
}
