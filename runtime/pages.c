// Pages in the browser, and the work beside an app.
// Part of the runtime of every program: see runtime.c.

#if defined(__APPLE__) && !defined(DESTRIER_WEB)
// ----- Apple's main thread ---------------------------------------------------------
//
// On macOS and iOS windows belong to the main thread (AppKit, UIKit), while
// the script runs on a thread of its own (for its large stack). The main
// thread waits for the script and meanwhile runs the jobs the script hands
// it: the graphics module's window, with its events and frames.

static pthread_mutex_t main_jobs_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t main_jobs_changed = PTHREAD_COND_INITIALIZER;
static void (*main_job)(void *) = NULL;
static void *main_job_data = NULL;
static bool main_job_done = false;
static bool main_script_done = false;
static bool main_jobs_served = false;

// Runs `job(data)` on the main thread and waits for it; at once when called
// there, or when the main thread is not waiting for jobs.
void destrier_on_main_thread(void (*job)(void *), void *data) {
    pthread_mutex_lock(&main_jobs_lock);
    if (pthread_main_np() || !main_jobs_served) {
        pthread_mutex_unlock(&main_jobs_lock);
        job(data);
        return;
    }
    while (main_job != NULL) {
        pthread_cond_wait(&main_jobs_changed, &main_jobs_lock);
    }
    main_job = job;
    main_job_data = data;
    main_job_done = false;
    pthread_cond_broadcast(&main_jobs_changed);
    while (!main_job_done) {
        pthread_cond_wait(&main_jobs_changed, &main_jobs_lock);
    }
    main_job = NULL;
    pthread_cond_broadcast(&main_jobs_changed);
    pthread_mutex_unlock(&main_jobs_lock);
}

// The main thread, until the script ends: the jobs handed to it.
static void serve_main_jobs(void) {
    pthread_mutex_lock(&main_jobs_lock);
    while (!main_script_done) {
        if (main_job != NULL && !main_job_done) {
            void (*job)(void *) = main_job;
            void *data = main_job_data;
            pthread_mutex_unlock(&main_jobs_lock);
            // The job may split its work on the pool (a window's layout).
            pool_main_slot();
            job(data);
            pthread_mutex_lock(&main_jobs_lock);
            main_job_done = true;
            pthread_cond_broadcast(&main_jobs_changed);
        } else {
            pthread_cond_wait(&main_jobs_changed, &main_jobs_lock);
        }
    }
    pthread_mutex_unlock(&main_jobs_lock);
}
#endif

static void *script_main(void *argument) {
    (void)argument;
    prepare_thread_stack();
    script_function();
#if defined(__APPLE__) && !defined(DESTRIER_WEB)
    pthread_mutex_lock(&main_jobs_lock);
    main_script_done = true;
    pthread_cond_broadcast(&main_jobs_changed);
    pthread_mutex_unlock(&main_jobs_lock);
#endif
    return NULL;
}

// ----- Parts of URLs ----------------------------------------------------------

// `url_escape`: `text` with what a part of a URL cannot have as it is
// written `%2F`: the URL's own signs, spaces, quotes, and the control
// characters, which browsers would drop.
String *destrier_url_escape(String *text) {
    static const char digits[] = "0123456789ABCDEF";
    size_t length = (size_t)text->length;
    char *made = allocate_bytes(length * 3 + 1);
    size_t at = 0;
    for (size_t index = 0; index < length; index++) {
        unsigned char byte = (unsigned char)text->bytes[index];
        if (byte <= ' ' || byte == 127 || strchr("%/?#&=+\"", byte) != NULL) {
            made[at++] = '%';
            made[at++] = digits[byte >> 4];
            made[at++] = digits[byte & 15];
        } else {
            made[at++] = (char)byte;
        }
    }
    String *escaped = destrier_string_new(made, (int64_t)at);
    free(made);
    return escaped;
}

static int url_digit(char digit) {
    return digit >= '0' && digit <= '9'   ? digit - '0'
           : digit >= 'a' && digit <= 'f' ? digit - 'a' + 10
           : digit >= 'A' && digit <= 'F' ? digit - 'A' + 10
                                          : -1;
}

// `url_unescape`: the other way, for every `%` with two digits. A text that
// would not be UTF-8 stays as it is.
String *destrier_url_unescape(String *text) {
    int64_t length = text->length, at = 0;
    char *made = allocate_bytes((size_t)length + 1);
    for (int64_t index = 0; index < length; index++) {
        int high = -1, low = -1;
        if (text->bytes[index] == '%' && index + 2 < length) {
            high = url_digit(text->bytes[index + 1]);
            low = url_digit(text->bytes[index + 2]);
        }
        if (high >= 0 && low >= 0) {
            made[at++] = (char)(high << 4 | low);
            index += 2;
        } else {
            made[at++] = text->bytes[index];
        }
    }
    for (int64_t index = 0; index < at;) {
        int64_t size = utf8_sequence((const unsigned char *)made, index, at);
        if (size == 0) {
            free(made);
            return string_retained(text);
        }
        index += size;
    }
    String *unescaped = destrier_string_new(made, at);
    free(made);
    return unescaped;
}

// ----- Pages in the browser ---------------------------------------------------
//
// The `browser` module's page keeps one function, `(String) -> String`, that
// answers the page's next event; each answer sets the one after it
// (`browser_next`). In the browser build the page's script (destrier.js)
// writes an event into memory and calls `destrier_page_event`, which gives
// the answer's text; `destrier_page_answer_length` gives its length.

#ifdef DESTRIER_WEB
static Closure *page_handler;
static Adapter1 page_adapter;
#else
#ifdef __linux__
#include <sys/syscall.h>
#endif

// The requests on standard input, read as they come: most in one piece.
static char page_input[4096];
static size_t page_input_start = 0;
static size_t page_input_end = 0;

// Reads exactly `length` bytes from standard input. False at its end.
static bool page_read_all(char *into, size_t length) {
    size_t done = 0;
    while (done < length) {
        if (page_input_start == page_input_end) {
            ssize_t got = read(0, page_input, sizeof page_input);
            if (got < 0 && errno == EINTR) {
                continue;
            }
            if (got <= 0) {
                return false;
            }
            page_input_start = 0;
            page_input_end = (size_t)got;
        }
        size_t have = page_input_end - page_input_start;
        size_t taken = have < length - done ? have : length - done;
        memcpy(into + done, page_input + page_input_start, taken);
        page_input_start += taken;
        done += taken;
    }
    return true;
}

static bool page_write_all(int descriptor, const char *bytes, size_t length) {
    size_t done = 0;
    while (done < length) {
        ssize_t wrote = write(descriptor, bytes + done, length - done);
        if (wrote < 0 && errno == EINTR) {
            continue;
        }
        if (wrote <= 0) {
            return false;
        }
        done += (size_t)wrote;
    }
    return true;
}

// Reads a line of at most `room` - 1 bytes from standard input. False at
// its end.
static bool page_read_line(char *line, size_t room) {
    size_t used = 0;
    for (;;) {
        char byte;
        if (!page_read_all(&byte, 1)) {
            return false;
        }
        if (byte == '\n') {
            line[used] = '\0';
            return true;
        }
        if (used + 1 >= room) {
            return false;
        }
        line[used++] = byte;
    }
}

// With DESTRIER_PAGE_RENDER=?serve, the page renders one path after
// another for its server (server.c, "Pages rendered per request"), which
// keeps a few such programs running instead of starting one per request.
// Each request comes on standard input as a line `<path length> <headers
// length>`, then the path and the headers to pass on (`name: value` lines);
// each answer goes to descriptor 3 as a line with its length, then the
// rendering, as one render prints it between its marks. What the page
// prints itself goes to standard output, which the server discards. The
// program stops at the end of its input. A panic stops it as it stops a
// single render: the server sees the answer missing and starts another.
static void page_serve(Closure *handler, Adapter1 adapter, const char *base) {
    // Where answers go: descriptor 3, or on Windows the pipe whose handle
    // the server names (it has no descriptor 3 to give).
    int answers = 3;
#ifdef DESTRIER_WINDOWS
    const char *handle = getenv("DESTRIER_PAGE_ANSWERS");
    answers = handle == NULL
                  ? -1
                  : _open_osfhandle((intptr_t)strtoull(handle, NULL, 10), _O_BINARY);
    if (answers < 0) {
        exit(1);
    }
#else
    // Descriptors the server had open when it started this program, and
    // did not mean to give it, close: a client's socket kept open here
    // would keep the client waiting.
#if defined(__linux__) && defined(SYS_close_range)
    if (syscall(SYS_close_range, 4U, ~0U, 0) != 0)
#endif
    {
        long most = sysconf(_SC_OPEN_MAX);
        for (long descriptor = 4; descriptor < (most > 0 && most < 65536 ? most : 65536);
             descriptor++) {
            close((int)descriptor);
        }
    }
#endif
    page_serving = true;
    destrier_retain(handler);
    for (;;) {
        char line[64];
        if (!page_read_line(line, sizeof line)) {
            exit(0);
        }
        char *after = NULL;
        unsigned long long path_length = strtoull(line, &after, 10);
        unsigned long long headers_length = strtoull(after, NULL, 10);
        if (path_length > (1u << 20) || headers_length > (1u << 20)) {
            exit(1);
        }
        char *path = allocate_bytes((size_t)path_length + 1);
        char *headers = allocate_bytes((size_t)headers_length + 1);
        if (!page_read_all(path, (size_t)path_length) ||
            !page_read_all(headers, (size_t)headers_length)) {
            exit(0);
        }
        path[path_length] = '\0';
        headers[headers_length] = '\0';
        free(page_headers_now);
        page_headers_now = headers;
        size_t room = (size_t)path_length + (base != NULL ? strlen(base) : 0) + 16;
        char *text = allocate_bytes(room);
        snprintf(text, room, "render\n%s\n%s", path, base != NULL ? base : "");
        free(path);
        String *argument = destrier_string_new(text, (int64_t)strlen(text));
        free(text);
        String *result = NULL;
        adapter(handler, &argument, &result);
        fflush(stdout);
        fflush(stderr);
        char length[32];
        int written = snprintf(length, sizeof length, "%lld\n", (long long)result->length);
        // In one write, so that the server wakes once.
        char *answer = allocate_bytes((size_t)written + (size_t)result->length);
        memcpy(answer, length, (size_t)written);
        memcpy(answer + written, result->bytes, (size_t)result->length);
        if (!page_write_all(answers, answer, (size_t)written + (size_t)result->length)) {
            exit(0);
        }
        free(answer);
        destrier_release(result);
    }
}
#endif

// Where a `ui` app runs (`ui_target` in Destrier): 0 in a window of its
// own, 1 in a browser's page, 2 rendering a page's HTML ahead (see
// destrier_browser_next), -1 in a window whose app's menus are in the
// system's menu bar.
int64_t destrier_ui_target(void) {
#ifdef DESTRIER_WEB
    return 1;
#else
    if (getenv("DESTRIER_PAGE_RENDER") != NULL) {
        return 2;
    }
    // (DESTRIER_MENU_CAPTURE: a test of that menu bar, see graphics.c.)
    if (getenv("DESTRIER_MENU_CAPTURE") != NULL) {
        return -1;
    }
#if defined(__APPLE__) && !defined(DESTRIER_IOS)
    return getenv("DESTRIER_GRAPHICS_CAPTURE") != NULL ? 0 : -1;
#else
    return 0;
#endif
#endif
}

void destrier_browser_next(Closure *handler, Adapter1 adapter) {
#ifndef DESTRIER_WEB
    // Built natively, a page is its own renderer: with DESTRIER_PAGE_RENDER
    // set to a path, it prints that path's ready-made HTML (see
    // `browser.dst`, "Ready-made HTML"), between the marks
    // "\x1e\x1edestrier-page\n" and "\n\x1e\x1e", and stops; set to `?paths`, the
    // paths it renders at build time. DESTRIER_PAGE_BASE is the server its
    // first fetches go to (none when empty).
    const char *wanted = getenv("DESTRIER_PAGE_RENDER");
    if (wanted != NULL) {
        static bool rendering = false;
        if (rendering) {
            // The page setting its next handler while it renders.
            return;
        }
        rendering = true;
        const char *base = getenv("DESTRIER_PAGE_BASE");
        if (strcmp(wanted, "?serve") == 0) {
            page_serve(handler, adapter, base);
        }
        char *text;
        if (strcmp(wanted, "?paths") == 0) {
            // With the server `paths_from` URLs are fetched from.
            size_t room = (base != NULL ? strlen(base) : 0) + 16;
            text = malloc(room);
            snprintf(text, room, "paths\n%s", base != NULL ? base : "");
        } else {
            size_t room = strlen(wanted) + (base != NULL ? strlen(base) : 0) + 16;
            text = malloc(room);
            snprintf(text, room, "render\n%s\n%s", wanted, base != NULL ? base : "");
        }
        String *argument = destrier_string_new(text, (int64_t)strlen(text));
        free(text);
        String *result = NULL;
        adapter(handler, &argument, &result);
        fflush(stderr);
        // Between marks, apart from what the program prints.
        fputs("\x1e\x1e" "destrier-page\n", stdout);
        fwrite(result->bytes, 1, (size_t)result->length, stdout);
        fputs("\n\x1e\x1e", stdout);
        fflush(stdout);
        exit(0);
    }
    fflush(stdout);
    fputs("error: a page runs in a browser: build it with `dst build --target web`, or "
          "use `page.test()` to try it here\n",
          stderr);
    exit(1);
#else
    destrier_retain(handler);
    Closure *previous = page_handler;
    page_handler = handler;
    page_adapter = adapter;
    if (previous != NULL) {
        destrier_release(previous);
    }
#endif
}

#ifdef DESTRIER_WEB
static String *page_answer;

// Room for an event of `length` bytes, which the script fills.
__attribute__((export_name("destrier_page_buffer"))) char *destrier_page_buffer(int32_t length) {
    return allocate_bytes((size_t)length + 1);
}

// Answers the event in `bytes` (from `destrier_page_buffer`, freed here).
__attribute__((export_name("destrier_page_event"))) const char *destrier_page_event(char *bytes,
                                                                               int32_t length) {
    String *argument = destrier_string_new(bytes, (int64_t)length);
    free(bytes);
    if (page_answer != NULL) {
        destrier_release(page_answer);
        page_answer = NULL;
    }
    if (page_handler == NULL) {
        destrier_release(argument);
        return "";
    }
    // The handler sets the next one while it runs: keep this one alive.
    Closure *handler = page_handler;
    destrier_retain(handler);
    String *result = NULL;
    page_adapter(handler, &argument, &result);
    destrier_release(handler);
    fflush(stdout);
    fflush(stderr);
    page_answer = result;
    return result->bytes;
}

// The program's start: its script runs, which starts the page. The page's
// script calls it once, after `_initialize`.
int32_t __main_argc_argv(int32_t argument_count, char **arguments);
__attribute__((export_name("destrier_page_main"))) int32_t destrier_page_main(void) {
    static char name[] = "page";
    static char *arguments[] = {name, NULL};
    int32_t code = __main_argc_argv(1, arguments);
    fflush(stdout);
    fflush(stderr);
    return code;
}

__attribute__((export_name("destrier_page_answer_length"))) int32_t destrier_page_answer_length(void) {
    return page_answer == NULL ? 0 : (int32_t)page_answer->length;
}
#endif

// ----- Work beside the app (`work` in library/device.dst) -----------------------
//
// `work(compute, done)` works a value out beside an app. In a window a
// thread does it (graphics.c) and the value is simply shared: values never
// change. In a page a Web Worker does it (destrier.js), in another instance of
// the same WebAssembly module whose memory starts as a copy of the page's:
// every closure, type and table is at the same address there, so the job is
// found by its number, but what it makes is not in the page's memory. The
// value comes back as bytes, written (`destrier_work_pack`) and read
// (`destrier_work_unpack`) along a plan of its type, a constant the compiler
// makes (src/codegen/work_plan.rs).

typedef void (*Adapter0)(Closure *function, void *result);

enum {
    WORK_NOT,       // cannot cross (a function, a generator)
    WORK_PLAIN,     // `size` bytes as they are
    WORK_INT,       // a small number's word, or a big number's object
    WORK_TEXT,      // String and Bytes
    WORK_LIST,      // `first`: the items
    WORK_MAP,       // `first`: the keys, `second`: the values (NULL: a set)
    WORK_OPTIONAL,  // a flag, then `first` at `offset`
    WORK_FALLIBLE,  // a flag, then `first` (the error) at `offset` or `second` at `offset2`
    WORK_CLASS,     // `count` fields in `entries`, in an object of `offset` bytes
    WORK_ANY,       // an object and its table, one of the `count` in `entries`
};

typedef struct WorkPlan WorkPlan;

typedef struct WorkEntry {
    int64_t offset;
    const WorkPlan *plan;
    const void *table;
} WorkEntry;

struct WorkPlan {
    int64_t kind;
    // Of a value where it is held: a pointer's for objects.
    int64_t size;
    const WorkPlan *first;
    const WorkPlan *second;
    const TypeInfo *first_info;
    const TypeInfo *second_info;
    // A class's drop function, or how a map compares its keys.
    void (*function)(void);
    int64_t offset;
    int64_t offset2;
    int64_t count;
    const WorkEntry *entries;
};

typedef struct WorkBytes {
    char *bytes;
    size_t length;
    size_t room;
    // The objects held more than once, already written, by address: open
    // addressing, a power of two places.
    const void **seen;
    uint32_t *places;
    size_t seen_room;
    uint32_t seen_count;
    // Reading: the shared objects read so far, by number.
    size_t at;
    void **shared;
    size_t shared_room;
} WorkBytes;

static void *work_memory(void *memory, size_t size) {
    void *grown = realloc(memory, size);
    if (grown == NULL) {
        out_of_memory();
    }
    return grown;
}

static void work_put(WorkBytes *out, const void *bytes, size_t length) {
    if (out->length + length > out->room) {
        out->room = (out->length + length) * 2 + 256;
        out->bytes = work_memory(out->bytes, out->room);
    }
    if (length > 0) {
        memcpy(out->bytes + out->length, bytes, length);
    }
    out->length += length;
}

static size_t work_place(const WorkBytes *out, const void *object) {
    size_t at = ((uintptr_t)object >> 4) * 0x9E3779B1u & (out->seen_room - 1);
    while (out->seen[at] != NULL && out->seen[at] != object) {
        at = (at + 1) & (out->seen_room - 1);
    }
    return at;
}

// Begins an object: 0, an object only this value holds; 1, one that may
// come again; 2 and its number, one written before (true: nothing follows).
static bool work_begin(WorkBytes *out, const Object *object) {
    char mark = 0;
    if (atomic_load_explicit(&object->count, memory_order_relaxed) == 1) {
        work_put(out, &mark, 1);
        return false;
    }
    if (out->seen_count * 2 >= out->seen_room) {
        const void **seen = out->seen;
        uint32_t *places = out->places;
        size_t room = out->seen_room;
        out->seen_room = room == 0 ? 64 : room * 2;
        out->seen = work_memory(NULL, out->seen_room * sizeof(void *));
        memset(out->seen, 0, out->seen_room * sizeof(void *));
        out->places = work_memory(NULL, out->seen_room * sizeof(uint32_t));
        for (size_t index = 0; index < room; index++) {
            if (seen[index] != NULL) {
                size_t at = work_place(out, seen[index]);
                out->seen[at] = seen[index];
                out->places[at] = places[index];
            }
        }
        free(seen);
        free(places);
    }
    size_t at = work_place(out, object);
    if (out->seen[at] != NULL) {
        mark = 2;
        work_put(out, &mark, 1);
        work_put(out, &out->places[at], sizeof(uint32_t));
        return true;
    }
    out->seen[at] = object;
    out->places[at] = out->seen_count++;
    mark = 1;
    work_put(out, &mark, 1);
    return false;
}

static void work_write(WorkBytes *out, const WorkPlan *plan, const char *value);

static void work_write_nodes(WorkBytes *out, const WorkPlan *plan, const Map *map,
                             const MapNode *node) {
    while (node != NULL) {
        work_write_nodes(out, plan, map, node->left);
        work_write(out, plan->first, node->entry);
        if (plan->second != NULL) {
            work_write(out, plan->second, node->entry + value_offset(map->key_type));
        }
        node = node->right;
    }
}

static void work_write(WorkBytes *out, const WorkPlan *plan, const char *value) {
    switch (plan->kind) {
    case WORK_PLAIN:
        work_put(out, value, (size_t)plan->size);
        return;
    case WORK_INT: {
        int64_t word = *(const int64_t *)value;
        if (is_small(word)) {
            work_put(out, &word, sizeof word);
            return;
        }
        const BigInt *big = big_of(word);
        int64_t head[3] = {0, big->negative, big->length};
        work_put(out, head, sizeof head);
        work_put(out, big->limbs, (size_t)big->length * sizeof(uint32_t));
        return;
    }
    case WORK_OPTIONAL:
        work_put(out, value, 1);
        if (*value & 1) {
            work_write(out, plan->first, value + plan->offset);
        }
        return;
    case WORK_FALLIBLE:
        work_put(out, value, 1);
        if (*value & 1) {
            work_write(out, plan->first, value + plan->offset);
        } else {
            work_write(out, plan->second, value + plan->offset2);
        }
        return;
    default:
        break;
    }
    const Object *object = *(const Object *const *)value;
    if (plan->kind == WORK_ANY) {
        // The object as its own class, known by its table.
        const void *table = ((const void *const *)value)[1];
        uint32_t index = 0;
        while (index < plan->count && plan->entries[index].table != table) {
            index++;
        }
        if (index == plan->count) {
            destrier_panic_text("a value of an unknown class came out of `work`");
        }
        work_put(out, &index, sizeof index);
        work_write(out, plan->entries[index].plan, (const char *)&object);
        return;
    }
    if (work_begin(out, object)) {
        return;
    }
    if (plan->kind == WORK_TEXT) {
        const String *text = (const String *)object;
        work_put(out, &text->length, sizeof text->length);
        work_put(out, text->bytes, (size_t)text->length);
    } else if (plan->kind == WORK_LIST) {
        const List *list = (const List *)object;
        int64_t size = plan->first->size;
        work_put(out, &list->length, sizeof list->length);
        if (plan->first->kind == WORK_PLAIN) {
            work_put(out, list->data, (size_t)(list->length * size));
            return;
        }
        for (int64_t index = 0; index < list->length; index++) {
            work_write(out, plan->first, list->data + index * size);
        }
    } else if (plan->kind == WORK_MAP) {
        const Map *map = (const Map *)object;
        work_put(out, &map->length, sizeof map->length);
        work_write_nodes(out, plan, map, map->root);
    } else {
        for (int64_t index = 0; index < plan->count; index++) {
            const WorkEntry *field = &plan->entries[index];
            work_write(out, field->plan, (const char *)object + field->offset);
        }
    }
}

static void work_get(WorkBytes *in, void *bytes, size_t length) {
    if (length > 0) {
        memcpy(bytes, in->bytes + in->at, length);
    }
    in->at += length;
}

static void work_read(WorkBytes *in, const WorkPlan *plan, char *value);

static void *work_read_object(WorkBytes *in, const WorkPlan *plan) {
    if (plan->kind == WORK_TEXT) {
        int64_t length;
        work_get(in, &length, sizeof length);
        String *text = destrier_string_new(in->bytes + in->at, length);
        in->at += (size_t)length;
        return text;
    }
    if (plan->kind == WORK_LIST) {
        int64_t length;
        int64_t size = plan->first->size;
        work_get(in, &length, sizeof length);
        List *list = destrier_list_new(plan->first_info, length);
        if (plan->first->kind == WORK_PLAIN) {
            work_get(in, list->data, (size_t)(length * size));
            return list;
        }
        for (int64_t index = 0; index < length; index++) {
            work_read(in, plan->first, list->data + index * size);
        }
        return list;
    }
    if (plan->kind == WORK_MAP) {
        int64_t length;
        work_get(in, &length, sizeof length);
        Map *map =
            destrier_map_new(plan->first_info, plan->second_info, (CompareFunction)plan->function);
        _Alignas(16) char key[plan->first->size > 0 ? plan->first->size : 1];
        _Alignas(16) char item[plan->second != NULL && plan->second->size > 0 ? plan->second->size
                                                                               : 1];
        for (int64_t index = 0; index < length; index++) {
            work_read(in, plan->first, key);
            if (plan->second != NULL) {
                work_read(in, plan->second, item);
            }
            map = destrier_map_with_owned(map, key, item);
        }
        return map;
    }
    char *object = destrier_allocate(plan->offset, (void (*)(Object *))plan->function);
    for (int64_t index = 0; index < plan->count; index++) {
        const WorkEntry *field = &plan->entries[index];
        work_read(in, field->plan, object + field->offset);
    }
    return object;
}

static void work_read(WorkBytes *in, const WorkPlan *plan, char *value) {
    switch (plan->kind) {
    case WORK_PLAIN:
        work_get(in, value, (size_t)plan->size);
        return;
    case WORK_INT: {
        int64_t word;
        work_get(in, &word, sizeof word);
        if (!is_small(word)) {
            int64_t head[2];
            work_get(in, head, sizeof head);
            BigInt *big = destrier_allocate(
                (int64_t)sizeof(BigInt) + head[1] * (int64_t)sizeof(uint32_t), NULL);
            big->negative = head[0];
            big->length = head[1];
            work_get(in, big->limbs, (size_t)head[1] * sizeof(uint32_t));
            word = (int64_t)(uintptr_t)big;
        }
        *(int64_t *)value = word;
        return;
    }
    case WORK_OPTIONAL:
    case WORK_FALLIBLE:
        memset(value, 0, (size_t)plan->size);
        work_get(in, value, 1);
        if (*value & 1) {
            work_read(in, plan->first, value + plan->offset);
        } else if (plan->kind == WORK_FALLIBLE) {
            work_read(in, plan->second, value + plan->offset2);
        }
        return;
    case WORK_ANY: {
        uint32_t index;
        work_get(in, &index, sizeof index);
        const WorkEntry *entry = &plan->entries[index];
        work_read(in, entry->plan, value);
        ((const void **)value)[1] = entry->table;
        return;
    }
    default:
        break;
    }
    char mark;
    work_get(in, &mark, 1);
    if (mark == 2) {
        uint32_t number;
        work_get(in, &number, sizeof number);
        destrier_retain(in->shared[number]);
        *(void **)value = in->shared[number];
        return;
    }
    // Its number was given before those of the objects in it.
    uint32_t number = in->seen_count;
    if (mark == 1) {
        in->seen_count++;
        if (number >= in->shared_room) {
            in->shared_room = in->shared_room * 2 + 64;
            in->shared = work_memory(in->shared, in->shared_room * sizeof(void *));
        }
    }
    void *object = work_read_object(in, plan);
    if (mark == 1) {
        in->shared[number] = object;
    }
    *(void **)value = object;
}

// Whether values of a plan can cross: no function anywhere in it. The plans
// met are kept in `seen`, as a type may hold itself.
static bool work_crosses(const WorkPlan *plan, const WorkPlan ***seen, size_t *count) {
    if (plan == NULL) {
        return true;
    }
    for (size_t index = 0; index < *count; index++) {
        if ((*seen)[index] == plan) {
            return true;
        }
    }
    if (plan->kind == WORK_NOT) {
        return false;
    }
    *seen = work_memory(*seen, (*count + 1) * sizeof(WorkPlan *));
    (*seen)[(*count)++] = plan;
    if (!work_crosses(plan->first, seen, count) || !work_crosses(plan->second, seen, count)) {
        return false;
    }
    for (int64_t index = 0; index < plan->count; index++) {
        if (!work_crosses(plan->entries[index].plan, seen, count)) {
            return false;
        }
    }
    return true;
}

// Whether the values of a type can come back from a Web Worker
// (`work_apart`).
bool destrier_work_apart(const WorkPlan *plan) {
    const WorkPlan **seen = NULL;
    size_t count = 0;
    bool crosses = work_crosses(plan, &seen, &count);
    free(seen);
    return crosses;
}

// A value as bytes (`work_pack`); it is borrowed.
String *destrier_work_pack(const char *value, const WorkPlan *plan) {
    WorkBytes out = {0};
    work_write(&out, plan, value);
    String *packed = destrier_string_new(out.bytes, (int64_t)out.length);
    free(out.bytes);
    free(out.seen);
    free(out.places);
    return packed;
}

// The value of these bytes, in a list of one (`work_unpack`).
List *destrier_work_unpack(String *packed, const WorkPlan *plan, const TypeInfo *info) {
    WorkBytes in = {.bytes = packed->bytes};
    List *list = destrier_list_new(info, 1);
    work_read(&in, plan, list->data);
    free(in.shared);
    return list;
}

// The work asked for and not taken back yet, by its number in the app.
typedef struct WorkJob {
    int64_t number;
    // Works the value out and packs it; the message of a packed value; the
    // message with nothing packed (each in a list of one).
    Closure *away;
    Adapter0 away_adapter;
    Closure *back;
    Adapter1 back_adapter;
    Closure *here;
    Adapter0 here_adapter;
    // What came of it: packed bytes, or the message.
    String *packed;
    List *message;
    struct WorkJob *next;
} WorkJob;

static WorkJob *work_jobs = NULL;
static pthread_mutex_t work_lock = PTHREAD_MUTEX_INITIALIZER;

static WorkJob *work_find(int64_t number) {
    pthread_mutex_lock(&work_lock);
    WorkJob *job = work_jobs;
    while (job != NULL && job->number != number) {
        job = job->next;
    }
    pthread_mutex_unlock(&work_lock);
    return job;
}

void destrier_work_give(int64_t number, Closure *away, Adapter0 away_adapter, Closure *back,
                        Adapter1 back_adapter, Closure *here, Adapter0 here_adapter) {
#ifndef DESTRIER_WEB
    if (getenv("DESTRIER_PAGE_RENDER") != NULL) {
        return;  // a page rendered ahead: nothing is worked out for it
    }
#endif
    WorkJob *job = work_memory(NULL, sizeof(WorkJob));
    *job = (WorkJob){
        .number = small_value(number),
        .away = away,
        .away_adapter = away_adapter,
        .back = back,
        .back_adapter = back_adapter,
        .here = here,
        .here_adapter = here_adapter,
    };
    destrier_retain(away);
    destrier_retain(back);
    destrier_retain(here);
    pthread_mutex_lock(&work_lock);
    job->next = work_jobs;
    work_jobs = job;
    pthread_mutex_unlock(&work_lock);
}

// The message of a job, worked out now unless it was before; the job is
// done with.
List *destrier_work_take(int64_t number, const TypeInfo *info) {
    WorkJob *job = work_find(small_value(number));
    if (job == NULL) {
        return destrier_list_new(info, 0);
    }
    pthread_mutex_lock(&work_lock);
    WorkJob **place = &work_jobs;
    while (*place != job) {
        place = &(*place)->next;
    }
    *place = job->next;
    pthread_mutex_unlock(&work_lock);
    List *message = job->message;
    if (message == NULL && job->packed != NULL) {
        String *packed = job->packed;
        job->back_adapter(job->back, &packed, &message);
    } else if (message == NULL) {
        job->here_adapter(job->here, &message);
    }
    destrier_release(job->away);
    destrier_release(job->back);
    destrier_release(job->here);
    free(job);
    return message;
}

#ifdef DESTRIER_WEB
// In the Web Worker: works a job out; its packed value, whose length
// `destrier_work_length` gives.
static String *work_packed = NULL;

__attribute__((export_name("destrier_work_run"))) const char *destrier_work_run(int32_t number) {
    WorkJob *job = work_find(number);
    if (job == NULL) {
        return NULL;
    }
    job->away_adapter(job->away, &work_packed);
    fflush(stdout);
    fflush(stderr);
    return work_packed->bytes;
}

__attribute__((export_name("destrier_work_length"))) int32_t destrier_work_length(void) {
    return work_packed == NULL ? 0 : (int32_t)work_packed->length;
}

// In the page: what the worker sent back for a job, in bytes from
// `destrier_page_buffer`, freed here.
__attribute__((export_name("destrier_work_answer"))) void
destrier_work_answer(int32_t number, char *bytes, int32_t length) {
    WorkJob *job = work_find(number);
    if (job != NULL && job->packed == NULL) {
        job->packed = destrier_string_new(bytes, length);
    }
    free(bytes);
}
#elif defined(DESTRIER_GRAPHICS)
// On a thread beside the app's: works out a job's message.
static void work_run(int64_t number) {
    WorkJob *job = work_find(number);
    if (job != NULL && job->message == NULL) {
        List *message = NULL;
        job->here_adapter(job->here, &message);
        job->message = message;
    }
}
#endif
