// The Destrier runtime, linked into every compiled program.
//
// Generated code and this file share the memory layouts described below; the
// code generator (src/codegen) mirrors them, so a change here needs the same
// change there.
//
// Memory: every heap value starts with an `Object` header holding its
// reference count and a `drop` function that releases what it points to.
// Counts are atomic (V1 of the spec's Memory section). A negative count marks
// a value that is never freed, such as a string literal. Releasing is
// iterative, so freeing a long chain of values cannot overflow the stack.
//
// Ownership convention: generated functions take their arguments owned and
// return owned values. The functions in this file borrow their arguments
// (they retain what they keep) and return owned values.

// pthreads, sigsetjmp and sysconf's processor count.
#define _GNU_SOURCE
#define _DARWIN_C_SOURCE

#include <errno.h>
#ifdef DESTRIER_WEB
// The browser build: one thread, no signals, no shared libraries (web.h).
#include "web.h"
#elif defined(DESTRIER_WINDOWS)
// A Windows app cross-built with MinGW-w64 (win32.h).
#include "win32.h"
#include <setjmp.h>
#else
#include <pthread.h>
#include <setjmp.h>
#include <signal.h>
#include <dlfcn.h>
#include <termios.h>
#endif
#include <unistd.h>
#include <dirent.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <inttypes.h>
#include <math.h>
#if defined(__SSE2__)
#include <emmintrin.h>
#endif
#include <stdatomic.h>
#ifndef destrier_setjmp
// Jumps out of the parsers on failure (win32.h has its own).
#define destrier_setjmp(buffer) setjmp(buffer)
#define destrier_longjmp(buffer, value) longjmp(buffer, value)
#endif
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#if !defined(DESTRIER_WEB) && !defined(DESTRIER_WINDOWS)
#include <fcntl.h>
// Sockets: closed as files are, and made to block or not through fcntl
// (win32.h gives Windows its own).
static inline int socket_close(int fd) {
    return close(fd);
}
static inline int socket_blocking(int fd, int blocking) {
    int flags = fcntl(fd, F_GETFL, 0);
    if (flags < 0) {
        return -1;
    }
    return fcntl(fd, F_SETFL, blocking ? flags & ~O_NONBLOCK : flags | O_NONBLOCK);
}
#endif
#ifdef __ANDROID__
// The system's properties (its time zone).
#include <sys/system_properties.h>
#endif
#if defined(__GLIBC__)
#include <malloc.h>
#elif defined(__APPLE__)
#include <malloc/malloc.h>
#endif

// ----- Objects and reference counting --------------------------------------

typedef struct Object {
    _Atomic int64_t count;
    void (*drop)(struct Object *object);
} Object;

static void out_of_memory(void) {
    fflush(stdout);
    fputs("panic: out of memory\n", stderr);
    exit(101);
}

// Destrier's objects (strings, lists, maps, class instances...) come from
// mimalloc in native programs (runtime/mimalloc): programs make and drop
// many small objects, often on other threads than the one that made them,
// where mimalloc is faster than the C library's malloc (strings and
// json_data in benchmarks/versus_python, 20% each). Only objects use it:
// they are made by `destrier_allocate`, grown by `object_resize` and freed by
// `destrier_release`, never by `free`. Other memory keeps `malloc`.
#if defined(DESTRIER_MIMALLOC)
void *mi_malloc(size_t size);
void *mi_realloc(void *memory, size_t size);
void mi_free(void *memory);
size_t mi_usable_size(const void *memory);
#define object_malloc mi_malloc
#define object_realloc mi_realloc
#define object_free mi_free
#else
#define object_malloc malloc
#define object_realloc realloc
#define object_free free
#endif

// An object's memory, grown or shrunk.
static void *object_resize(void *object, size_t size) {
    void *memory = object_realloc(object, size);
    if (memory == NULL) {
        out_of_memory();
    }
    return memory;
}

static void *allocate_bytes(size_t size) {
    void *memory = malloc(size);
    if (memory == NULL) {
        out_of_memory();
    }
    return memory;
}

// The pool's threads are numbered from 0, the thread running the script
// (see "The thread pool" below).
#define MAXIMUM_THREADS 256
static _Thread_local int thread_index;
// Set on threads outside the pool that run Destrier code (a web server's
// connections, server.c): their blocks run in order, on the thread.
static _Thread_local bool serial_thread;

// Objects allocated and not yet freed, checked at the end of the program
// when the environment variable DESTRIER_CHECK_LEAKS is set. Each thread
// counts in a slot of its own (an object freed on another thread than the
// one that made it makes one count negative), so that allocating costs no
// write to memory other threads write too; the sum is read once all is
// done.
typedef struct LiveCount {
    _Alignas(64) _Atomic int64_t count;
} LiveCount;
static LiveCount live_objects[MAXIMUM_THREADS];
// A thread outside the pool counts in a thread-local of its own (one shared
// slot made every connection of a web server write the same cache line),
// added to `serial_live_total` when the thread ends (`serial_thread_end`).
static _Thread_local int64_t serial_live;
static _Atomic int64_t serial_live_total;

static inline void count_live(int64_t change) {
    if (serial_thread) {
        serial_live += change;
        return;
    }
    _Atomic int64_t *count = &live_objects[thread_index].count;
    atomic_store_explicit(count, atomic_load_explicit(count, memory_order_relaxed) + change,
                          memory_order_relaxed);
}

// Called by a thread outside the pool before it ends.
static inline void serial_thread_end(void) {
    atomic_fetch_add_explicit(&serial_live_total, serial_live, memory_order_relaxed);
    serial_live = 0;
}

// Set once `within` or `first_of` left some work behind (see "Limits on
// work" below): what it holds is not a leak.
static _Atomic bool limit_left;

static int64_t live_total(void) {
    int64_t total = atomic_load(&serial_live_total);
    for (int index = 0; index < MAXIMUM_THREADS; index++) {
        total += atomic_load(&live_objects[index].count);
    }
    return total;
}

// The most objects alive at once, tracked only with DESTRIER_STATS.
static bool track_peak;
static _Atomic int64_t tracked_objects;
static _Atomic int64_t peak_objects;

void *destrier_allocate(int64_t size, void (*drop)(Object *)) {
    Object *object = object_malloc((size_t)size);
    if (object == NULL) {
        out_of_memory();
    }
    count_live(1);
    if (track_peak) {
        int64_t live = atomic_fetch_add_explicit(&tracked_objects, 1, memory_order_relaxed) + 1;
        int64_t peak = atomic_load_explicit(&peak_objects, memory_order_relaxed);
        while (live > peak && !atomic_compare_exchange_weak_explicit(&peak_objects, &peak, live,
                                                                      memory_order_relaxed,
                                                                      memory_order_relaxed)) {
        }
    }
    atomic_init(&object->count, 1);
    object->drop = drop;
    return object;
}

// Whether another thread may touch objects this one touches: 1 while a
// block runs on the pool (`run_on_pool`, which `map` and `filter` on the pool
// use too) or once the runtime has started threads of its own that run
// Destrier code (a web server's workers, job runners, a Redis channel's
// handler, the debugger's listener); 0 otherwise. While it is 0, exactly one
// thread runs Destrier code, so counting a reference needs no atomic step: a
// plain load and store do, which costs a fraction of a locked instruction
// (strings and json_data in benchmarks/versus_python spent 10 to 16% of
// their time on the locked steps, on one thread).
//
// `sharing_reasons` counts the blocks on the pool and, as one, the threads of
// the runtime's own. It only changes on a thread that touches objects: a
// block's owner adds one before it queues the block's first node, and takes
// it back once every node has finished (it read the block's count of nodes
// left at zero, so it comes after each node's last count); a thread starting
// threads of its own adds one before the first starts, for good. The flag
// changes only when the count leaves or reaches zero, which only the one
// running thread can do, so that recursions splitting into blocks on many
// threads do not make its cache line bounce between them. A thread that
// reads 0 is the only one running, and stays so until it changes the flag
// itself. Generated code counts inline the same way
// (src/codegen/inline.rs), reading the flag first, before the object's count.
_Alignas(64) _Atomic int32_t destrier_sharing;
static _Alignas(64) _Atomic int32_t sharing_reasons;

static inline bool counting_alone(void) {
    return atomic_load_explicit(&destrier_sharing, memory_order_acquire) == 0;
}

static void sharing_begin(void) {
    if (atomic_fetch_add(&sharing_reasons, 1) == 0) {
        atomic_store(&destrier_sharing, 1);
    }
}

// A block on the pool often has nodes left on one thread only: the others
// found nothing to do. That thread is then the only one running Destrier
// code, though blocks are still on the pool, and may count without atomic
// steps until it gives another thread something to run
// (`sharing_resume`). An app's frame spent a third of its time on atomic
// counts while three threads slept.
//
// `running_threads` counts the threads of the pool that may touch objects.
// A thread takes itself off once it has nothing to run. Whoever puts it
// back does so before what lets others think it is still off: a thread
// taking a node counts itself before it takes the node off `queued`, and
// the thread finishing the last node of another one's block counts the
// owner before it says the block is done (`finish_node`). So a thread that
// reads no node queued, and then one thread running, is that thread.
static _Alignas(64) _Atomic int32_t running_threads = 1;
// Set for good once the runtime has threads of its own (see above).
static _Atomic bool sharing_always;

// By the one thread running, before another may start.
static inline void sharing_resume(void) {
    if (atomic_load_explicit(&destrier_sharing, memory_order_relaxed) == 0) {
        atomic_store(&destrier_sharing, 1);
    }
}

static void sharing_end(void) {
    if (atomic_fetch_sub(&sharing_reasons, 1) == 1) {
        atomic_store(&destrier_sharing, 0);
    }
}

// For the threads of the runtime's own that run Destrier code, before the
// first of them starts: from then on, counts are always atomic.
void destrier_sharing_forever(void) {
    if (!atomic_exchange(&sharing_always, true)) {
        sharing_begin();
        sharing_resume();
    }
}

static inline void retain_object(Object *object) {
    if (object == NULL) {
        return;
    }
    bool alone = counting_alone();
    int64_t count = atomic_load_explicit(&object->count, memory_order_relaxed);
    if (count < 0) {
        return;
    }
    if (alone) {
        atomic_store_explicit(&object->count, count + 1, memory_order_relaxed);
    } else {
        atomic_fetch_add_explicit(&object->count, 1, memory_order_relaxed);
    }
}

void destrier_retain(void *value) {
    retain_object(value);
}

// An object the compiler put in the stack frame of the function that made
// it, because nothing can hold it once that function returns (src/escape.rs):
// its count starts at STACK_OBJECT + 1, so that it is never 1 (never reused
// in place), and its drop runs when the count comes back to STACK_OBJECT, at
// the very moment a heap object would be freed, but its memory is not
// freed. It is dropped at once, even inside another drop, since its frame
// may end as soon as this release returns.
#define STACK_OBJECT ((int64_t)1 << 48)

static void drop_stack_object(Object *object) {
    if (object->drop != NULL) {
        object->drop(object);
    }
}

// For the release the compiler inlines into generated code (inline.rs).
void destrier_drop_stack_object(void *value) {
    drop_stack_object(value);
}

// Objects whose count reached zero, waiting for their drop to run. Dropping
// one releases its children, which land here instead of recursing.
static _Thread_local Object **pending;
static _Thread_local size_t pending_count;
static _Thread_local size_t pending_capacity;
static _Thread_local bool draining;

void destrier_release_last(void *value);

static inline void release_object(Object *object) {
    if (object == NULL) {
        return;
    }
    bool alone = counting_alone();
    int64_t previous = atomic_load_explicit(&object->count, memory_order_relaxed);
    if (previous < 0) {
        return;
    }
    if (alone) {
        atomic_store_explicit(&object->count, previous - 1, memory_order_relaxed);
    } else {
        previous = atomic_fetch_sub_explicit(&object->count, 1, memory_order_acq_rel);
    }
    if (previous != 1) {
        if (previous == STACK_OBJECT + 1) {
            drop_stack_object(object);
        }
        return;
    }
    destrier_release_last(object);
}

void destrier_release(void *value) {
    release_object(value);
}

// The `retain` and `release` of the type information (see `TypeInfo`) of
// every type whose value is one object (strings, lists, maps, class
// instances, functions...): a list of them is dropped with no call per
// element (`list_drop`).
void destrier_retain_slot(void *slot) {
    retain_object(*(Object **)slot);
}

void destrier_release_slot(void *slot) {
    release_object(*(Object **)slot);
}

// Before a value read from the field at `offset` of `holder` is added to in
// place: when nothing else holds `holder`, and nothing reads the field after
// this (the compiler knows, see src/codegen/reuse.rs), the field gives up its
// reference, so that the value may have one holder only. The field is empty
// from then on.
void destrier_give_up_field(Object *holder, int64_t offset) {
    int64_t count = atomic_load_explicit(&holder->count, memory_order_acquire);
    if (count != 1 && count != STACK_OBJECT + 1) {
        return;
    }
    Object **field = (Object **)((char *)holder + offset);
    Object *value = *field;
    *field = NULL;
    release_object(value);
}

static inline void free_object(Object *object) {
    if (object->drop != NULL) {
        object->drop(object);
    }
    object_free(object);
    count_live(-1);
    if (track_peak) {
        atomic_fetch_sub_explicit(&tracked_objects, 1, memory_order_relaxed);
    }
}

// The end of a release that took the count to zero: drops the object. The
// compiler inlines the start of `destrier_release` (the tests and the
// decrement) into generated code and calls this only for the last one.
void destrier_release_last(void *value) {
    Object *object = value;
    if (draining) {
        if (pending_count == pending_capacity) {
            pending_capacity = pending_capacity == 0 ? 64 : pending_capacity * 2;
            pending = realloc(pending, pending_capacity * sizeof(Object *));
            if (pending == NULL) {
                out_of_memory();
            }
        }
        pending[pending_count++] = object;
        return;
    }
    draining = true;
    free_object(object);
    while (pending_count > 0) {
        free_object(pending[--pending_count]);
    }
    draining = false;
}

static void print_statistics(void);
static void stores_clear(void);
#if defined(DESTRIER_GRAPHICS) && !defined(DESTRIER_WEB)
static void graphics_clear(void);
#endif
#if defined(DESTRIER_SOUND_PLAYER) && !defined(DESTRIER_WEB)
static void sound_clear(void);
#endif

// Called when the script reaches its end. Returns the exit code.
// How many `expect` checks failed: the program then ends with code 1.
static atomic_int_fast64_t expect_failures;

#ifndef DESTRIER_WEB
#ifdef __APPLE__
#include <mach-o/dyld.h>
#endif
// What separates the folders of a list (DESTRIER_GRAPHICS_LIBRARIES): `;`
// on Windows, where a path holds `:` after its drive letter.
#ifdef DESTRIER_WINDOWS
#define DESTRIER_LIST_SEPARATOR ";"
#else
#define DESTRIER_LIST_SEPARATOR ":"
#endif
// How to install a library, in the message that says it is missing.
#if defined(__APPLE__) && !defined(DESTRIER_IOS)
#define DESTRIER_BREW(name) " (`brew install " name "`)"
#else
#define DESTRIER_BREW(name) ""
#endif
// The path of the program that runs, with `/` between folders, into `own`;
// empty when the system does not say.
__attribute__((unused)) static void program_path(char *own, size_t size) {
    own[0] = '\0';
#if defined(DESTRIER_WINDOWS)
    DWORD length = GetModuleFileNameA(NULL, own, (DWORD)size);
    own[length < (DWORD)size ? length : 0] = '\0';
    for (char *at = own; *at != '\0'; at++) {
        if (*at == '\\') {
            *at = '/';
        }
    }
#elif defined(__linux__)
    ssize_t length = readlink("/proc/self/exe", own, size - 1);
    own[length > 0 ? length : 0] = '\0';
#elif defined(__APPLE__)
    uint32_t length = (uint32_t)size;
    char found[4096];
    if (_NSGetExecutablePath(own, &length) != 0 || realpath(own, found) == NULL) {
        own[0] = '\0';
    } else {
        snprintf(own, size, "%s", found);
    }
#endif
}

// The folders beside the program where the libraries it loads may be (the
// graphics and sound parts), separated by `:`, appended to `folders`: its
// own folder, and on macOS also the `Frameworks` folder of its app bundle,
// then Homebrew's.
__attribute__((unused)) static void program_library_folders(char *folders, size_t size) {
    char own[4096];
    program_path(own, sizeof own);
    char *slash = strrchr(own, '/');
    if (slash == NULL) {
        return;
    }
    *slash = '\0';
    size_t used = strlen(folders);
    snprintf(folders + used, size - used, "%s%s", used > 0 ? DESTRIER_LIST_SEPARATOR : "", own);
#ifdef __APPLE__
    used = strlen(folders);
    // A macOS app's Contents/Frameworks; an iOS app's own Frameworks.
    snprintf(folders + used, size - used, ":%s/../Frameworks:%s/Frameworks", own, own);
#ifndef DESTRIER_IOS
    // Then where Homebrew installs, where macOS does not look by itself.
    used = strlen(folders);
    snprintf(folders + used, size - used, ":/opt/homebrew/lib:/usr/local/lib");
#endif
#endif
}
#endif

static void with_close_all(void);

int32_t destrier_finish(void) {
    with_close_all();
    fflush(stdout);
    print_statistics();
    // What stores hold lives until the end, and is not a leak.
    stores_clear();
#if defined(DESTRIER_GRAPHICS) && !defined(DESTRIER_WEB)
    // Nor are the images and models apps keep once read. (A page's app
    // goes on after its script ends.)
    graphics_clear();
#endif
#if defined(DESTRIER_SOUND_PLAYER) && !defined(DESTRIER_WEB)
    // Nor the sounds still playing.
    sound_clear();
#endif
    int64_t live = live_total();
    if (getenv("DESTRIER_CHECK_LEAKS") != NULL && live != 0 && !atomic_load(&limit_left)) {
        fprintf(stderr, "leak: %" PRId64 " objects were never freed\n", live);
        return 3;
    }
    return atomic_load(&expect_failures) > 0 ? 1 : 0;
}

// ----- Panics and script failure -------------------------------------------

typedef struct String {
    Object header;
    int64_t length;
    char bytes[];  // UTF-8, followed by a NUL that is not part of the text
} String;

// A panic inside a task does not stop the program at once: the statements
// written before the one that panicked still run (spec item 43). The task
// runner catches it at its `Boundary`, and the block that holds the task
// raises it again once those statements are done, up to the script, which
// prints it and stops. A panic outside any task stops at once.
typedef struct Boundary {
    sigjmp_buf jump;
    struct Boundary *outer;
    // `stays_here` when it was set up, as a panic leaves it.
    int32_t stays;
} Boundary;

static _Thread_local Boundary *boundary;
// Above 0 while nothing this thread runs may go on the pool: calls run alone
// to see how long they take by themselves (see `run_chunks`), or the thread
// reads rows that other threads wait for (`destrier_sql_batch_claim`).
static _Thread_local int32_t stays_here;
// The message of the panic being carried to the innermost boundary.
static _Thread_local char *panic_message;

static char *copy_text(const char *text) {
    size_t length = strlen(text) + 1;
    char *copy = allocate_bytes(length);
    memcpy(copy, text, length);
    return copy;
}

// `exit(code)` travels like a panic, so that the statements written before
// it still run and the first of several statements leaving at once wins
// (spec item 43). Its message is this mark followed by the code.
#define EXIT_MARK "\x1b" "exit "

static bool is_exit(const char *message) {
    return message != NULL && strncmp(message, EXIT_MARK, strlen(EXIT_MARK)) == 0;
}

#ifndef DESTRIER_WEB
static void with_abandon(char *above);
static void with_close_all(void);
#else
// A page opens nothing that outlives it.
static void with_close_all(void) {}
#endif

// Stops the program with the code an `exit` message carries. Open atomic
// groups are dropped: their held output is never written, staged files are
// removed at exit, and their transactions end with the connections.
static _Noreturn void finish_exit(const char *message) {
    int code = atoi(message + strlen(EXIT_MARK));
    with_close_all();
    fflush(stdout);
    fflush(stderr);
    print_statistics();
    exit(code);
}

// Raises a panic whose message the caller gives up.
static _Noreturn void raise_panic(char *message) {
#ifdef DESTRIER_WEB
    // The page's script throws, unwinding to the event that ran this.
    fflush(stdout);
    if (is_exit(message)) {
        char stopped[64];
        snprintf(stopped, sizeof stopped, "the page called exit(%s)",
                 message + strlen(EXIT_MARK));
        destrier_web_panic(stopped, (int32_t)strlen(stopped));
    }
    destrier_web_panic(message, (int32_t)strlen(message));
#endif
    if (boundary != NULL) {
#ifndef DESTRIER_WEB
        with_abandon((char *)boundary);
#endif
        panic_message = message;
        stays_here = boundary->stays;
        siglongjmp(boundary->jump, 1);
    }
    if (is_exit(message)) {
        finish_exit(message);
    }
    with_close_all();
    fflush(stdout);
    fprintf(stderr, "panic: %s\n", message);
    print_statistics();
    exit(101);
}

_Noreturn void destrier_panic_text(const char *message) {
    raise_panic(copy_text(message));
}

// Where the last panics were written (`shop.dst:12 total`), by their
// message, which goes from thread to thread as it is.
typedef struct PanicPlace {
    const char *message;
    const char *place;
} PanicPlace;
#define PANIC_PLACES 32
static PanicPlace panic_places[PANIC_PLACES];
static size_t panic_place_next;
static pthread_mutex_t panic_place_lock = PTHREAD_MUTEX_INITIALIZER;

// The place of a panic, or NULL; forgotten once asked.
__attribute__((unused)) static const char *panic_place(const char *message) {
    const char *found = NULL;
    pthread_mutex_lock(&panic_place_lock);
    for (size_t index = 0; index < PANIC_PLACES; index++) {
        if (message != NULL && panic_places[index].message == message) {
            found = panic_places[index].place;
            panic_places[index] = (PanicPlace){0};
        }
    }
    pthread_mutex_unlock(&panic_place_lock);
    return found;
}

// `panic(message)`, written at `place` (NULL when not known).
_Noreturn void destrier_panic(String *message, const char *place) {
    char *copy = copy_text(message->bytes);
    // Forgets another one whose message was here.
    panic_place(copy);
    if (boundary != NULL && place != NULL) {
        pthread_mutex_lock(&panic_place_lock);
        panic_places[panic_place_next++ % PANIC_PLACES] = (PanicPlace){copy, place};
        pthread_mutex_unlock(&panic_place_lock);
    }
    raise_panic(copy);
}

// ----- Limits on work ----------------------------------------------------------
//
// `within` and `first_of` (time.dst) run functions whose result may come too
// late to matter: past the time limit, or once another one finished first.
// Each runs under a `Limit`, which the nodes of its blocks run under too,
// wherever they run. Once the limit is over, no effect starts any more: the
// compiler puts `destrier_limit_check` before each one, and the check leaves
// the work the way a panic does, with this mark as its message. See
// `destrier_first_finished`.
#define LIMIT_MARK "\x1b" "over"

typedef struct Limit {
    struct Limit *outer;
    _Atomic int32_t holders;
    _Atomic bool over;
    // For work that runs on the thread that waits for it: when it is over
    // (`now()`), or INT64_MAX.
    int64_t deadline;
} Limit;

static _Thread_local Limit *current_limit;
// Where a thread is in the trace of a request (observe.c), or NULL. The
// nodes of a block take it over from the thread that reached the block.
#ifdef DESTRIER_OBSERVE
typedef struct TraceContext {
    unsigned char trace[16];
    unsigned char span[8];
    bool kept;
    // Where the server is told the route of the request it answers.
    char *route;
} TraceContext;
static bool trace_on;
static _Thread_local TraceContext *trace_current;
#endif
static int64_t now(void);

static bool is_limit(const char *message) {
    return message != NULL && strcmp(message, LIMIT_MARK) == 0;
}

static bool limit_over(const Limit *limit) {
    for (; limit != NULL; limit = limit->outer) {
        if (atomic_load_explicit(&limit->over, memory_order_acquire) ||
            (limit->deadline != INT64_MAX && now() >= limit->deadline)) {
            return true;
        }
    }
    return false;
}

void destrier_limit_check(void) {
#ifndef DESTRIER_WEB
    if (current_limit != NULL && limit_over(current_limit)) {
        raise_panic(copy_text(LIMIT_MARK));
    }
#endif
}

String *destrier_int_to_string(int64_t word);

// `exit(code)`: stops the program with `code`, from 0 to 255.
_Noreturn void destrier_exit(int64_t word) {
    // A small Int is tagged: its value shifted left, with the low bit set.
    if ((word & 1) == 0 || (word >> 1) < 0 || (word >> 1) > 255) {
        String *text = destrier_int_to_string(word);
        size_t length = (size_t)text->length + 64;
        char *message = allocate_bytes(length);
        snprintf(message, length, "exit code %s is not between 0 and 255", text->bytes);
        raise_panic(message);
    }
    char message[32];
    snprintf(message, sizeof message, EXIT_MARK "%d", (int)(word >> 1));
    raise_panic(copy_text(message));
}

String *destrier_string_new(const char *bytes, int64_t length);


// A failure passed up at the top level of the script: print it and stop.
_Noreturn void destrier_script_failed(String *message) {
    with_close_all();
    fflush(stdout);
    fprintf(stderr, "error: %s\n", message->bytes);
    print_statistics();
    exit(1);
}

// ----- expect ----------------------------------------------------------------

static pthread_mutex_t expect_lock = PTHREAD_MUTEX_INITIALIZER;

// A failed `expect(condition)`: where it is and, for a comparison, its two
// sides. Written to the file `DESTRIER_EXPECT_REPORT` names (`dst test`
// sets it), else to standard error, at once: an atomic block does not hold
// it. The program goes on, and ends with code 1.
void destrier_expect_failed(String *place, String *left, String *right) {
    atomic_fetch_add(&expect_failures, 1);
    pthread_mutex_lock(&expect_lock);
    const char *path = getenv("DESTRIER_EXPECT_REPORT");
    FILE *report = path != NULL ? fopen(path, "a") : NULL;
    FILE *out = report != NULL ? report : stderr;
    fflush(stdout);
    fprintf(out, "expect failed: %s\n", place->bytes);
    if (left != NULL && right != NULL) {
        fprintf(out, "  left:  %s\n  right: %s\n", left->bytes, right->bytes);
    }
    if (report != NULL) {
        fclose(report);
    } else {
        fflush(stderr);
    }
    pthread_mutex_unlock(&expect_lock);
}

// ----- Strings ---------------------------------------------------------------

String *destrier_string_new(const char *bytes, int64_t length) {
    String *string = destrier_allocate((int64_t)sizeof(String) + length + 1, NULL);
    string->length = length;
    memcpy(string->bytes, bytes, (size_t)length);
    string->bytes[length] = '\0';
    return string;
}

static String *string_from_c(const char *text) {
    return destrier_string_new(text, (int64_t)strlen(text));
}

String *destrier_string_concat(String *left, String *right) {
    int64_t length = left->length + right->length;
    String *string = destrier_allocate((int64_t)sizeof(String) + length + 1, NULL);
    string->length = length;
    memcpy(string->bytes, left->bytes, (size_t)left->length);
    memcpy(string->bytes + left->length, right->bytes, (size_t)right->length);
    string->bytes[length] = '\0';
    return string;
}

// The pieces of an interpolated string joined at once, without the strings
// in between that joining them two by two would make. Releases the pieces.
String *destrier_string_concat_all(String **pieces, int64_t count) {
    int64_t length = 0;
    for (int64_t index = 0; index < count; index++) {
        length += pieces[index]->length;
    }
    String *string = destrier_allocate((int64_t)sizeof(String) + length + 1, NULL);
    string->length = length;
    int64_t written = 0;
    for (int64_t index = 0; index < count; index++) {
        memcpy(string->bytes + written, pieces[index]->bytes, (size_t)pieces[index]->length);
        written += pieces[index]->length;
        destrier_release(pieces[index]);
    }
    string->bytes[length] = '\0';
    return string;
}

// The memory an object may grow into without moving, when the allocator
// says (0 when it does not).
static inline size_t object_room(const void *object) {
#if defined(DESTRIER_MIMALLOC)
    return mi_usable_size(object);
#elif defined(__GLIBC__)
    return malloc_usable_size((void *)object);
#elif defined(__APPLE__)
    return malloc_size(object);
#else
    (void)object;
    return 0;
#endif
}

// An interpolated string whose first piece is a string the code gives up
// (`"{out},"` reading `out` for the last time, see reuse.rs): when nothing
// else holds that string, the other pieces are added to its end in place,
// growing it by half again when it is full, so that text built a piece at a
// time (the JSON writers, json.rs) takes linear time instead of copying
// everything written so far at every step. Otherwise it joins the pieces as
// `destrier_string_concat_all` does. Releases the pieces.
String *destrier_string_append_all(String **pieces, int64_t count) {
    String *first = pieces[0];
    if (atomic_load_explicit(&first->header.count, memory_order_acquire) != 1) {
        return destrier_string_concat_all(pieces, count);
    }
    int64_t length = first->length;
    for (int64_t index = 1; index < count; index++) {
        length += pieces[index]->length;
    }
    size_t needed = sizeof(String) + (size_t)length + 1;
    if (object_room(first) < needed) {
        first = object_resize(first, needed + needed / 2);
    }
    int64_t written = first->length;
    for (int64_t index = 1; index < count; index++) {
        memcpy(first->bytes + written, pieces[index]->bytes, (size_t)pieces[index]->length);
        written += pieces[index]->length;
        destrier_release(pieces[index]);
    }
    first->length = length;
    first->bytes[length] = '\0';
    return first;
}

bool destrier_string_equal(String *left, String *right) {
    return left->length == right->length &&
           memcmp(left->bytes, right->bytes, (size_t)left->length) == 0;
}

// Byte order, which for UTF-8 is the order of code points.
// Byte order (memcmp's, so code point order for UTF-8), compared 8 bytes at
// a time: map keys and sorted strings are mostly short, where a call to
// memcmp costs more than the comparison.
static inline int64_t string_order(const String *left, const String *right) {
    if (left == right) {
        return 0;
    }
    int64_t shorter = left->length < right->length ? left->length : right->length;
    int64_t index = 0;
    for (; index + 8 <= shorter; index += 8) {
        uint64_t a, b;
        memcpy(&a, left->bytes + index, 8);
        memcpy(&b, right->bytes + index, 8);
        if (a != b) {
            a = __builtin_bswap64(a);
            b = __builtin_bswap64(b);
            return a < b ? -1 : 1;
        }
    }
    if (index < shorter && shorter >= 8) {
        // The last 8 bytes, whose start was already found equal.
        uint64_t a, b;
        memcpy(&a, left->bytes + shorter - 8, 8);
        memcpy(&b, right->bytes + shorter - 8, 8);
        if (a != b) {
            a = __builtin_bswap64(a);
            b = __builtin_bswap64(b);
            return a < b ? -1 : 1;
        }
        index = shorter;
    }
    for (; index < shorter; index++) {
        unsigned char a = (unsigned char)left->bytes[index];
        unsigned char b = (unsigned char)right->bytes[index];
        if (a != b) {
            return a < b ? -1 : 1;
        }
    }
    return left->length < right->length ? -1 : (left->length > right->length ? 1 : 0);
}

int64_t destrier_string_compare(String *left, String *right) {
    return string_order(left, right);
}

// The number of characters (Unicode code points), not bytes.
// How many of the 8 bytes of `word` start a UTF-8 character: those that are
// not continuation bytes (10xxxxxx).
static inline int64_t starts_in_word(uint64_t word) {
    uint64_t continuations = (word & ~(word << 1) & 0x8080808080808080ULL) >> 7;
    // One 0 or 1 per byte, summed into the top byte (no popcount
    // instruction is needed).
    return 8 - (int64_t)((continuations * 0x0101010101010101ULL) >> 56);
}

// How many bytes at the start of `bytes` are ASCII (below 0x80), looked at
// 32 bytes at a time: most text, and most of every request and body, is.
static inline int64_t ascii_run(const unsigned char *bytes, int64_t length) {
    int64_t index = 0;
    for (; index + 32 <= length; index += 32) {
        uint64_t a, b, c, d;
        memcpy(&a, bytes + index, 8);
        memcpy(&b, bytes + index + 8, 8);
        memcpy(&c, bytes + index + 16, 8);
        memcpy(&d, bytes + index + 24, 8);
        if (((a | b | c | d) & 0x8080808080808080ULL) != 0) {
            break;
        }
    }
    for (; index + 8 <= length; index += 8) {
        uint64_t word;
        memcpy(&word, bytes + index, 8);
        if ((word & 0x8080808080808080ULL) != 0) {
            break;
        }
    }
    while (index < length && bytes[index] < 0x80) {
        index++;
    }
    return index;
}

// The characters in UTF-8 text, 8 bytes at a time. Long text adds up its
// continuation bytes per byte lane in one word, 32 bytes a step, and sums
// the lanes every 248 words, before any lane can pass 255.
static int64_t utf8_characters(const char *bytes, int64_t length) {
    int64_t count = 0;
    int64_t index = 0;
    const uint64_t high = 0x8080808080808080ULL;
    const uint64_t lanes = 0x00FF00FF00FF00FFULL;
    while (index + 32 <= length) {
        int64_t words = (length - index) / 8;
        words = words > 248 ? 248 : words & ~(int64_t)3;
        uint64_t sums = 0;
        for (int64_t end = index + words * 8; index < end; index += 32) {
            uint64_t a, b, c, d;
            memcpy(&a, bytes + index, 8);
            memcpy(&b, bytes + index + 8, 8);
            memcpy(&c, bytes + index + 16, 8);
            memcpy(&d, bytes + index + 24, 8);
            sums += ((a & ~(a << 1) & high) >> 7) + ((b & ~(b << 1) & high) >> 7) +
                    ((c & ~(c << 1) & high) >> 7) + ((d & ~(d << 1) & high) >> 7);
        }
        uint64_t pairs = (sums & lanes) + ((sums >> 8) & lanes);
        int64_t continuations = (int64_t)((pairs * 0x0001000100010001ULL) >> 48);
        count += words * 8 - continuations;
    }
    for (; index + 8 <= length; index += 8) {
        uint64_t word;
        memcpy(&word, bytes + index, 8);
        count += starts_in_word(word);
    }
    // What is left, fewer than 8 bytes, read as one word with zeros above
    // (each counted as a character, and taken off again).
    int64_t left = length - index;
    if (left > 0) {
        const unsigned char *rest = (const unsigned char *)bytes + index;
        uint64_t word;
        if (left >= 4) {
            uint32_t low, high_part;
            memcpy(&low, rest, 4);
            memcpy(&high_part, rest + left - 4, 4);
            word = low | (uint64_t)high_part << (left - 4) * 8;
        } else {
            word = rest[0] | (uint64_t)rest[left / 2] << left / 2 * 8 |
                   (uint64_t)rest[left - 1] << (left - 1) * 8;
        }
        count += starts_in_word(word) - (8 - left);
    }
    return count;
}

// The bytes of a short text are read as the last ones of a block that starts
// before them, in the object's own header: no text is shorter than a branch
// foresees then, and lengths that vary (names, words) cost no wrong guesses.
_Static_assert(offsetof(String, bytes) >= 16, "sixteen bytes of a String come before its text");

int64_t destrier_string_length(String *string) {
    int64_t length = string->length;
#if defined(__SSE2__)
    if (length <= 16) {
        __m128i last = _mm_loadu_si128((const __m128i *)(string->bytes + length - 16));
        // The bytes that go on with a character are 0x80 to 0xBF, the lowest
        // there are as signed ones.
        unsigned going_on = (unsigned)_mm_movemask_epi8(_mm_cmplt_epi8(last, _mm_set1_epi8(-64)));
        going_on >>= 16 - length;
        return __builtin_expect(going_on == 0, 1) ? length : length - __builtin_popcount(going_on);
    }
#endif
    return utf8_characters(string->bytes, length);
}

// The fewest decimal digits that read back as a double (runtime/ryu.c,
// appended to this file).
static void ryu_shortest(double value, uint64_t *digits, int32_t *exponent);

// A whole number below 10^15 shows all its digits, then `.0`: 40.0, -0.0.
static void float_whole_text(double value, char *text) {
    uint64_t whole = (uint64_t)fabs(value);
    char digits[24];
    int count = 0;
    do {
        digits[count++] = (char)('0' + whole % 10);
        whole /= 10;
    } while (whole != 0);
    size_t length = 0;
    if (signbit(value)) {
        text[length++] = '-';
    }
    while (count > 0) {
        text[length++] = digits[--count];
    }
    memcpy(text + length, ".0", 3);
}

// The text `float_text` gives for a finite value that is not 0, from its
// fewest digits (Ryu): what `%.*g` gives with that many digits, a whole
// number below 10^17 with all its digits and `.0`.
static void float_text_shortest(double value, char *text) {
    uint64_t mantissa;
    int32_t exponent;
    ryu_shortest(value, &mantissa, &exponent);
    char digits[24];
    int count = 0;
    char backward[24];
    do {
        backward[count++] = (char)('0' + mantissa % 10);
        mantissa /= 10;
    } while (mantissa != 0);
    for (int index = 0; index < count; index++) {
        digits[index] = backward[count - 1 - index];
    }
    // The power of ten of the first digit.
    int leading = exponent + count - 1;
    size_t length = 0;
    if (value < 0) {
        text[length++] = '-';
    }
    if (leading >= count && leading < 17) {
        // Whole: every digit, then `.0`. From 2^53 on, doubles are whole
        // numbers and their exact digits are shown; below, the fewest
        // digits and zeros are those digits.
        double magnitude = fabs(value);
        if (magnitude >= 9007199254740992.0) {
            uint64_t whole = (uint64_t)magnitude;
            count = 0;
            do {
                backward[count++] = (char)('0' + whole % 10);
                whole /= 10;
            } while (whole != 0);
            while (count > 0) {
                text[length++] = backward[--count];
            }
        } else {
            memcpy(text + length, digits, (size_t)count);
            length += (size_t)count;
            for (int index = count; index <= leading; index++) {
                text[length++] = '0';
            }
        }
        memcpy(text + length, ".0", 3);
        return;
    }
    if (leading < -4 || leading >= count) {
        // d.ddde+XX, as %g writes it.
        text[length++] = digits[0];
        if (count > 1) {
            text[length++] = '.';
            memcpy(text + length, digits + 1, (size_t)count - 1);
            length += (size_t)count - 1;
        }
        text[length++] = 'e';
        text[length++] = leading < 0 ? '-' : '+';
        int power = leading < 0 ? -leading : leading;
        if (power >= 100) {
            text[length++] = (char)('0' + power / 100);
        }
        text[length++] = (char)('0' + power / 10 % 10);
        text[length++] = (char)('0' + power % 10);
        text[length] = '\0';
        return;
    }
    if (leading < 0) {
        text[length++] = '0';
        text[length++] = '.';
        for (int index = leading + 1; index < 0; index++) {
            text[length++] = '0';
        }
        memcpy(text + length, digits, (size_t)count);
        length += (size_t)count;
        text[length] = '\0';
        return;
    }
    memcpy(text + length, digits, (size_t)leading + 1);
    length += (size_t)leading + 1;
    text[length++] = '.';
    if (count > leading + 1) {
        memcpy(text + length, digits + leading + 1, (size_t)(count - leading - 1));
        length += (size_t)(count - leading - 1);
    } else {
        text[length++] = '0';
    }
    text[length] = '\0';
}

// Writes the shortest text that reads back as `value` into `text` (at least
// 64 bytes), as `to_string` shows it: always with a decimal point or an
// exponent so that it reads as a Float (3.0, 0.1, 1e+20); whole numbers
// below 10^17 with all their digits (40.0, not 4e+01).
static void float_text(double value, char *text) {
    if (value == floor(value) && fabs(value) < 1e15) {
        float_whole_text(value, text);
        return;
    }
    if (!isfinite(value)) {
        snprintf(text, 64, "%g", value);
        return;
    }
    float_text_shortest(value, text);
}

String *destrier_float_to_string(double value) {
    char text[64];
    float_text(value, text);
    return string_from_c(text);
}

// `value` rounded half away from zero to `decimals` digits after the point,
// written without trailing zeros (or a point when none are left).
static void float_short_digits(char *out, size_t room, double value, int decimals) {
    double scale = pow(10.0, decimals);
    double rounded = round(value * scale) / scale;
    snprintf(out, room, "%.*f", decimals, rounded);
    if (strchr(out, '.') != NULL) {
        size_t length = strlen(out);
        while (length > 0 && out[length - 1] == '0') {
            out[--length] = '\0';
        }
        if (length > 0 && out[length - 1] == '.') {
            out[--length] = '\0';
        }
    }
}

// Digits before the point of `value` (at least 1).
static int float_whole_digits(double value) {
    return value < 1.0 ? 1 : (int)floor(log10(value)) + 1;
}

// A number short enough to read at a glance (`to_short`): `digits`
// significant digits (3 by default, at least 1), trailing zeros dropped,
// and a suffix for each thousand: 1.23K, 45.6M, 7.1B, then T, Qa, Qi, Sx,
// Sp, Oc, No and Dc (10^33); past that, 1.23e36. Rounding that reaches the
// next thousand moves to its suffix (999,999 is "1M", never "1000K").
String *destrier_float_to_short(double value, int64_t digits) {
    if (isnan(value) || isinf(value)) {
        return destrier_float_to_string(value);
    }
    static const char *const suffixes[] = {"",   "K",  "M",  "B",  "T",  "Qa",
                                           "Qi", "Sx", "Sp", "Oc", "No", "Dc"};
    int wanted = digits < 1 ? 1 : digits > 17 ? 17 : (int)digits;
    const char *sign = value < 0 ? "-" : "";
    double size = fabs(value);
    char number[64], text[96];
    int group = size < 1000.0 ? 0 : (int)floor(log10(size) / 3.0);
    for (;;) {
        double part = size / pow(1000.0, group);
        int decimals = wanted - float_whole_digits(part);
        float_short_digits(number, sizeof number, part, decimals < 0 ? 0 : decimals);
        if (strtod(number, NULL) >= 1000.0 && group < 12) {
            group++;
            continue;
        }
        break;
    }
    if (group <= 11) {
        // "-0" is "0".
        if (strtod(number, NULL) == 0.0) {
            sign = "";
        }
        snprintf(text, sizeof text, "%s%s%s", sign, number, suffixes[group]);
        return string_from_c(text);
    }
    int exponent = (int)floor(log10(size));
    double mantissa = size / pow(10.0, exponent);
    float_short_digits(number, sizeof number, mantissa, wanted - 1);
    if (strtod(number, NULL) >= 10.0) {
        exponent++;
        float_short_digits(number, sizeof number, mantissa / 10.0, wanted - 1);
    }
    snprintf(text, sizeof text, "%s%se%d", sign, number, exponent);
    return string_from_c(text);
}

// The number with exactly `decimals` digits after the point (none for 0).
// It rounds the number's shortest decimal form (the digits `to_string`
// shows), half away from zero like `round`, so 2.5 gives "3" and 1.005 with
// two decimals gives "1.01". Never "-0.00". Infinity and NaN read as
// `to_string` gives them.
String *destrier_float_to_string_with(double value, int64_t decimals) {
    if (isnan(value) || isinf(value)) {
        return destrier_float_to_string(value);
    }
    if (decimals < 0) {
        decimals = 0;
    }
    if (decimals > 100) {
        decimals = 100;
    }
    // The shortest digits that read back as the same number: d.ddd e exponent.
    char text[64];
    for (int precision = 1; precision <= 17; precision++) {
        snprintf(text, sizeof text, "%.*e", precision - 1, value);
        if (strtod(text, NULL) == value) {
            break;
        }
    }
    bool negative = text[0] == '-';
    char digits[40];
    int64_t count = 0;
    const char *cursor = text + (negative ? 1 : 0);
    for (; *cursor != 'e'; cursor++) {
        if (*cursor >= '0' && *cursor <= '9') {
            digits[count++] = *cursor;
        }
    }
    int64_t exponent = strtol(cursor + 1, NULL, 10);
    // `digits` stand for 0.d1d2... times 10^(exponent + 1): `whole` of them
    // come before the point. Keep `whole + decimals` of them, rounded.
    int64_t whole = exponent + 1;
    int64_t keep = whole + decimals;
    // Room for a carry digit in front, then the kept digits.
    int64_t size = (keep > 0 ? keep : 0) + 1;
    char *kept = allocate_bytes((size_t)size);
    kept[0] = '0';
    for (int64_t index = 0; index < size - 1; index++) {
        kept[index + 1] = index < count ? digits[index] : '0';
    }
    if (keep >= 0 && keep < count && digits[keep] >= '5') {
        int64_t index = size - 1;
        while (kept[index] == '9') {
            kept[index] = '0';
            index--;
        }
        kept[index]++;
    }
    // Digits before the point: the carry slot and `whole` more of `kept`, or
    // just "0" when the number is below 0.1.
    int64_t integer_digits = whole >= 0 ? whole + 1 : 1;
    int64_t length = (negative ? 1 : 0) + integer_digits + (decimals > 0 ? 1 + decimals : 0);
    char *out = allocate_bytes((size_t)length + 1);
    int64_t written = 0;
    bool all_zero = true;
    if (negative) {
        out[written++] = '-';
    }
    int64_t start = written;
    for (int64_t index = 0; index < integer_digits; index++) {
        char digit = whole >= 0 ? kept[index] : '0';
        out[written++] = digit;
        all_zero = all_zero && digit == '0';
    }
    if (decimals > 0) {
        out[written++] = '.';
        for (int64_t index = 0; index < decimals; index++) {
            // Fraction digit `index` is digit `whole + index` (+1 for the
            // carry slot in front); before the carry slot it is a zero.
            int64_t position = whole + index + 1;
            char digit = position >= 0 && position < size ? kept[position] : '0';
            out[written++] = digit;
            all_zero = all_zero && digit == '0';
        }
    }
    out[written] = '\0';
    // Drop one leading zero of the integer part (the carry slot) when unused.
    char *shown = out + start;
    while (shown[0] == '0' && shown[1] >= '0' && shown[1] <= '9') {
        shown++;
    }
    if (negative && !all_zero) {
        shown--;
        shown[0] = '-';
    }
    String *result = string_from_c(shown);
    free(kept);
    free(out);
    return result;
}

String *destrier_bool_to_string(int64_t value) {
    return string_from_c(value ? "true" : "false");
}

// ----- Integers ---------------------------------------------------------------
//
// An `Int` never overflows: it grows as big as it needs to. Generated code
// keeps an `Int` in one 64-bit word. When the lowest bit is 1 the word holds
// a small integer in its upper 63 bits (`value * 2 + 1`); otherwise it is a
// pointer to a `BigInt` object, counted like any other object. A BigInt is
// always too big to be small, so every number has exactly one form, and two
// small words are equal exactly when their numbers are.
//
// Generated code does small arithmetic itself and calls these functions when
// an operand is big or a result does not fit. Arguments are borrowed;
// results are owned.

#define SMALL_MAX (((int64_t)1 << 62) - 1)
#define SMALL_MIN (-((int64_t)1 << 62))

typedef struct BigInt {
    Object header;
    int64_t negative;  // 1 for a negative number
    int64_t length;    // limbs in use; the last one is not zero
    uint32_t limbs[];  // magnitude, least significant first
} BigInt;

static inline bool is_small(int64_t word) {
    return (word & 1) != 0;
}

static inline int64_t small_value(int64_t word) {
    return word >> 1;
}

static inline int64_t small_word(int64_t value) {
    return (int64_t)(((uint64_t)value << 1) | 1);
}

static inline BigInt *big_of(int64_t word) {
    return (BigInt *)(intptr_t)word;
}

void destrier_int_retain(int64_t word) {
    if (!is_small(word) && word != 0) {
        destrier_retain(big_of(word));
    }
}

void destrier_int_release(int64_t word) {
    if (!is_small(word) && word != 0) {
        destrier_release(big_of(word));
    }
}

// The `retain` and `release` of an Int's type information: the runtime
// recognizes them, so that a list of Ints is dropped, copied or filtered
// with only a test of each word (most are small, and own nothing).
void destrier_retain_int_slot(void *slot) {
    destrier_int_retain(*(int64_t *)slot);
}

void destrier_release_int_slot(void *slot) {
    destrier_int_release(*(int64_t *)slot);
}

// A number as sign and magnitude, borrowed from a word. Small numbers use
// the two limbs of `storage`.
typedef struct Magnitude {
    bool negative;
    int64_t length;
    const uint32_t *limbs;
    uint32_t storage[2];
} Magnitude;

static void magnitude_of(int64_t word, Magnitude *out) {
    if (is_small(word)) {
        int64_t value = small_value(word);
        out->negative = value < 0;
        uint64_t size = value < 0 ? 0 - (uint64_t)value : (uint64_t)value;
        out->storage[0] = (uint32_t)size;
        out->storage[1] = (uint32_t)(size >> 32);
        out->length = size == 0 ? 0 : (size >> 32) == 0 ? 1 : 2;
        out->limbs = out->storage;
    } else {
        BigInt *big = big_of(word);
        out->negative = big->negative != 0;
        out->length = big->length;
        out->limbs = big->limbs;
    }
}

// Makes the word for a number, taking ownership of nothing: `limbs` is
// copied when the number is big.
static int64_t make_int(bool negative, const uint32_t *limbs, int64_t length) {
    while (length > 0 && limbs[length - 1] == 0) {
        length--;
    }
    if (length <= 2) {
        uint64_t size = length == 0 ? 0 : length == 1 ? limbs[0]
                                                      : ((uint64_t)limbs[1] << 32) | limbs[0];
        if (!negative && size <= (uint64_t)SMALL_MAX) {
            return small_word((int64_t)size);
        }
        if (negative && size <= (uint64_t)SMALL_MAX + 1) {
            return small_word((int64_t)(0 - size));
        }
    }
    BigInt *big = destrier_allocate((int64_t)(sizeof(BigInt) + (size_t)length * sizeof(uint32_t)),
                                  NULL);
    big->negative = negative ? 1 : 0;
    big->length = length;
    memcpy(big->limbs, limbs, (size_t)length * sizeof(uint32_t));
    return (int64_t)(intptr_t)big;
}

int64_t destrier_int_from_i64(int64_t value) {
    if (value >= SMALL_MIN && value <= SMALL_MAX) {
        return small_word(value);
    }
    uint64_t size = value < 0 ? 0 - (uint64_t)value : (uint64_t)value;
    uint32_t limbs[2] = {(uint32_t)size, (uint32_t)(size >> 32)};
    return make_int(value < 0, limbs, 2);
}

static int compare_magnitudes(const Magnitude *a, const Magnitude *b) {
    if (a->length != b->length) {
        return a->length < b->length ? -1 : 1;
    }
    for (int64_t index = a->length - 1; index >= 0; index--) {
        if (a->limbs[index] != b->limbs[index]) {
            return a->limbs[index] < b->limbs[index] ? -1 : 1;
        }
    }
    return 0;
}

// -1, 0 or 1.
int64_t destrier_int_compare(int64_t a, int64_t b) {
    if (is_small(a) && is_small(b)) {
        return a < b ? -1 : a > b ? 1 : 0;
    }
    Magnitude x, y;
    magnitude_of(a, &x);
    magnitude_of(b, &y);
    bool x_zero = x.length == 0, y_zero = y.length == 0;
    if (x.negative != y.negative && !(x_zero && y_zero)) {
        return x.negative ? -1 : 1;
    }
    int order = compare_magnitudes(&x, &y);
    return x.negative ? -order : order;
}

bool destrier_int_equal(int64_t a, int64_t b) {
    if (is_small(a) || is_small(b)) {
        return a == b;
    }
    return destrier_int_compare(a, b) == 0;
}

static uint32_t *scratch(int64_t length) {
    return allocate_bytes((size_t)(length > 0 ? length : 1) * sizeof(uint32_t));
}

// |a| + |b| into a buffer of max(length) + 1 limbs.
static int64_t add_magnitudes(const Magnitude *a, const Magnitude *b, uint32_t *out) {
    const Magnitude *longer = a->length >= b->length ? a : b;
    const Magnitude *shorter = longer == a ? b : a;
    uint64_t carry = 0;
    int64_t index = 0;
    for (; index < longer->length; index++) {
        uint64_t sum = (uint64_t)longer->limbs[index] + carry;
        if (index < shorter->length) {
            sum += shorter->limbs[index];
        }
        out[index] = (uint32_t)sum;
        carry = sum >> 32;
    }
    out[index] = (uint32_t)carry;
    return index + 1;
}

// |a| - |b| where |a| >= |b|.
static int64_t subtract_magnitudes(const Magnitude *a, const Magnitude *b, uint32_t *out) {
    int64_t borrow = 0;
    for (int64_t index = 0; index < a->length; index++) {
        int64_t difference = (int64_t)a->limbs[index] - borrow;
        if (index < b->length) {
            difference -= b->limbs[index];
        }
        borrow = difference < 0 ? 1 : 0;
        out[index] = (uint32_t)(difference + (borrow << 32));
    }
    return a->length;
}

static int64_t add_signed(const Magnitude *x, bool x_negative, const Magnitude *y,
                          bool y_negative) {
    int64_t size = (x->length > y->length ? x->length : y->length) + 1;
    uint32_t *out = scratch(size);
    int64_t result;
    if (x_negative == y_negative) {
        int64_t length = add_magnitudes(x, y, out);
        result = make_int(x_negative, out, length);
    } else if (compare_magnitudes(x, y) >= 0) {
        int64_t length = subtract_magnitudes(x, y, out);
        result = make_int(x_negative, out, length);
    } else {
        int64_t length = subtract_magnitudes(y, x, out);
        result = make_int(y_negative, out, length);
    }
    free(out);
    return result;
}

int64_t destrier_int_add(int64_t a, int64_t b) {
    if (is_small(a) && is_small(b)) {
        return destrier_int_from_i64(small_value(a) + small_value(b));
    }
    Magnitude x, y;
    magnitude_of(a, &x);
    magnitude_of(b, &y);
    return add_signed(&x, x.negative, &y, y.negative);
}

int64_t destrier_int_subtract(int64_t a, int64_t b) {
    if (is_small(a) && is_small(b)) {
        return destrier_int_from_i64(small_value(a) - small_value(b));
    }
    Magnitude x, y;
    magnitude_of(a, &x);
    magnitude_of(b, &y);
    return add_signed(&x, x.negative, &y, !y.negative);
}

int64_t destrier_int_negate(int64_t a) {
    if (is_small(a)) {
        return destrier_int_from_i64(-small_value(a));
    }
    BigInt *big = big_of(a);
    return make_int(big->negative == 0, big->limbs, big->length);
}

int64_t destrier_int_multiply(int64_t a, int64_t b) {
    Magnitude x, y;
    magnitude_of(a, &x);
    magnitude_of(b, &y);
    int64_t length = x.length + y.length;
    uint32_t *out = scratch(length);
    memset(out, 0, (size_t)(length > 0 ? length : 1) * sizeof(uint32_t));
    for (int64_t i = 0; i < x.length; i++) {
        uint64_t carry = 0;
        for (int64_t j = 0; j < y.length; j++) {
            uint64_t product = (uint64_t)x.limbs[i] * y.limbs[j] + out[i + j] + carry;
            out[i + j] = (uint32_t)product;
            carry = product >> 32;
        }
        out[i + y.length] = (uint32_t)carry;
    }
    int64_t result = make_int(x.negative != y.negative, out, length);
    free(out);
    return result;
}

static int leading_zeros(uint32_t value) {
    int count = 0;
    while ((value & 0x80000000u) == 0) {
        value <<= 1;
        count++;
    }
    return count;
}

// Divides magnitudes, truncating: quotient into `quotient` (u->length -
// v->length + 1 limbs), remainder into `remainder` (v->length limbs).
// Knuth's algorithm D, as written in Hacker's Delight (divmnu).
static void divide_magnitudes(const Magnitude *u, const Magnitude *v, uint32_t *quotient,
                              uint32_t *remainder) {
    int64_t m = u->length, n = v->length;
    if (m < n) {
        memcpy(remainder, u->limbs, (size_t)m * sizeof(uint32_t));
        memset(remainder + m, 0, (size_t)(n - m) * sizeof(uint32_t));
        quotient[0] = 0;
        return;
    }
    if (n == 1) {
        uint64_t rest = 0;
        for (int64_t j = m - 1; j >= 0; j--) {
            uint64_t current = (rest << 32) | u->limbs[j];
            quotient[j] = (uint32_t)(current / v->limbs[0]);
            rest = current % v->limbs[0];
        }
        remainder[0] = (uint32_t)rest;
        return;
    }
    const uint64_t base = (uint64_t)1 << 32;
    int shift = leading_zeros(v->limbs[n - 1]);
    uint32_t *vn = scratch(n);
    uint32_t *un = scratch(m + 1);
    for (int64_t i = n - 1; i > 0; i--) {
        vn[i] = (v->limbs[i] << shift) |
                (shift == 0 ? 0 : (uint32_t)((uint64_t)v->limbs[i - 1] >> (32 - shift)));
    }
    vn[0] = v->limbs[0] << shift;
    un[m] = shift == 0 ? 0 : (uint32_t)((uint64_t)u->limbs[m - 1] >> (32 - shift));
    for (int64_t i = m - 1; i > 0; i--) {
        un[i] = (u->limbs[i] << shift) |
                (shift == 0 ? 0 : (uint32_t)((uint64_t)u->limbs[i - 1] >> (32 - shift)));
    }
    un[0] = u->limbs[0] << shift;
    for (int64_t j = m - n; j >= 0; j--) {
        uint64_t top = ((uint64_t)un[j + n] << 32) | un[j + n - 1];
        uint64_t estimate = top / vn[n - 1];
        uint64_t rest = top % vn[n - 1];
        while (estimate >= base || estimate * vn[n - 2] > ((rest << 32) | un[j + n - 2])) {
            estimate--;
            rest += vn[n - 1];
            if (rest >= base) {
                break;
            }
        }
        int64_t borrow = 0;
        for (int64_t i = 0; i < n; i++) {
            uint64_t product = estimate * vn[i];
            int64_t difference = (int64_t)un[i + j] - borrow - (int64_t)(product & 0xFFFFFFFFu);
            un[i + j] = (uint32_t)difference;
            borrow = (int64_t)(product >> 32) - (difference >> 32);
        }
        int64_t difference = (int64_t)un[j + n] - borrow;
        un[j + n] = (uint32_t)difference;
        quotient[j] = (uint32_t)estimate;
        if (difference < 0) {
            quotient[j]--;
            uint64_t carry = 0;
            for (int64_t i = 0; i < n; i++) {
                uint64_t sum = (uint64_t)un[i + j] + vn[i] + carry;
                un[i + j] = (uint32_t)sum;
                carry = sum >> 32;
            }
            un[j + n] += (uint32_t)carry;
        }
    }
    for (int64_t i = 0; i < n; i++) {
        remainder[i] = (un[i] >> shift) |
                       (shift == 0 ? 0 : (uint32_t)((uint64_t)un[i + 1] << (32 - shift)));
    }
    free(vn);
    free(un);
}

// Truncating division and its remainder, whose sign follows `a` (as `/` and
// `%` on small numbers). `b` is not zero; generated code checks first.
static void int_divide(int64_t a, int64_t b, int64_t *quotient_out, int64_t *remainder_out) {
    Magnitude x, y;
    magnitude_of(a, &x);
    magnitude_of(b, &y);
    int64_t quotient_length = x.length >= y.length ? x.length - y.length + 1 : 1;
    uint32_t *quotient = scratch(quotient_length);
    uint32_t *remainder = scratch(y.length);
    memset(quotient, 0, (size_t)quotient_length * sizeof(uint32_t));
    divide_magnitudes(&x, &y, quotient, remainder);
    if (quotient_out != NULL) {
        *quotient_out = make_int(x.negative != y.negative, quotient, quotient_length);
    }
    if (remainder_out != NULL) {
        *remainder_out = make_int(x.negative, remainder, y.length);
    }
    free(quotient);
    free(remainder);
}

int64_t destrier_int_divide(int64_t a, int64_t b) {
    if (is_small(a) && is_small(b)) {
        return destrier_int_from_i64(small_value(a) / small_value(b));
    }
    int64_t quotient;
    int_divide(a, b, &quotient, NULL);
    return quotient;
}

int64_t destrier_int_remainder(int64_t a, int64_t b) {
    if (is_small(a) && is_small(b)) {
        return small_word(small_value(a) % small_value(b));
    }
    int64_t remainder;
    int_divide(a, b, NULL, &remainder);
    return remainder;
}

String *destrier_int_to_string(int64_t word) {
    if (is_small(word)) {
        // Digits written from the end, without printf.
        char text[24];
        char *end = text + sizeof text;
        char *cursor = end;
        int64_t value = small_value(word);
        uint64_t magnitude = value < 0 ? 0 - (uint64_t)value : (uint64_t)value;
        do {
            *--cursor = (char)('0' + magnitude % 10);
            magnitude /= 10;
        } while (magnitude != 0);
        if (value < 0) {
            *--cursor = '-';
        }
        return destrier_string_new(cursor, end - cursor);
    }
    // Peel off nine decimal digits at a time.
    BigInt *big = big_of(word);
    int64_t length = big->length;
    uint32_t *rest = scratch(length);
    memcpy(rest, big->limbs, (size_t)length * sizeof(uint32_t));
    size_t capacity = (size_t)length * 10 + 2;
    char *digits = allocate_bytes(capacity);
    size_t count = 0;
    while (length > 0) {
        uint64_t carry = 0;
        for (int64_t index = length - 1; index >= 0; index--) {
            uint64_t current = (carry << 32) | rest[index];
            rest[index] = (uint32_t)(current / 1000000000u);
            carry = current % 1000000000u;
        }
        while (length > 0 && rest[length - 1] == 0) {
            length--;
        }
        for (int digit = 0; digit < 9 && (length > 0 || carry > 0); digit++) {
            digits[count++] = (char)('0' + carry % 10);
            carry /= 10;
        }
    }
    if (big->negative) {
        digits[count++] = '-';
    }
    for (size_t i = 0; i < count / 2; i++) {
        char swap = digits[i];
        digits[i] = digits[count - 1 - i];
        digits[count - 1 - i] = swap;
    }
    String *text = destrier_string_new(digits, (int64_t)count);
    free(digits);
    free(rest);
    return text;
}

// The value of a digit in bases up to 36 (`a` and `A` are 10), or 99.
static int digit_value(char digit) {
    if (digit >= '0' && digit <= '9') {
        return digit - '0';
    }
    if (digit >= 'a' && digit <= 'z') {
        return digit - 'a' + 10;
    }
    if (digit >= 'A' && digit <= 'Z') {
        return digit - 'A' + 10;
    }
    return 99;
}

// Reads the digits of a number written in `base` (an optional sign, then
// digits) into an Int.
static bool int_from_digits_in(const char *text, int64_t length, int base, int64_t *out) {
    int64_t index = 0;
    bool negative = false;
    if (index < length && (text[index] == '-' || text[index] == '+')) {
        negative = text[index] == '-';
        index++;
    }
    if (index == length) {
        return false;
    }
    // A digit holds under 6 bits (base 36), and 9 decimal digits fit a limb.
    int64_t capacity = base == 10 ? (length - index) / 9 + 2 : (length - index) * 6 / 32 + 2;
    uint32_t *limbs = scratch(capacity);
    int64_t used = 0;
    for (; index < length; index++) {
        int digit = digit_value(text[index]);
        if (digit >= base) {
            free(limbs);
            return false;
        }
        uint64_t carry = (uint64_t)digit;
        for (int64_t limb = 0; limb < used; limb++) {
            uint64_t value = (uint64_t)limbs[limb] * (uint64_t)base + carry;
            limbs[limb] = (uint32_t)value;
            carry = value >> 32;
        }
        if (carry != 0) {
            limbs[used++] = (uint32_t)carry;
        }
    }
    *out = make_int(negative, limbs, used);
    free(limbs);
    return true;
}

// Reads decimal digits (an optional sign, then digits) into an Int.
static bool int_from_digits(const char *text, int64_t length, int64_t *out) {
    return int_from_digits_in(text, length, 10, out);
}

// An integer literal too big for 64 bits.
int64_t destrier_int_from_text(const char *text) {
    int64_t value = small_word(0);
    int_from_digits(text, (int64_t)strlen(text), &value);
    return value;
}

// Whole text only: an optional sign then digits, no spaces.
bool destrier_string_to_int(String *string, int64_t *out) {
    return int_from_digits(string->bytes, string->length, out);
}

static void check_base(const char *method, int64_t base) {
    if (base < 2 || base > 36) {
        char message[96];
        snprintf(message, sizeof message, "%s(%lld): a base is from 2 to 36", method,
                 (long long)base);
        destrier_panic_text(message);
    }
}

// `text.to_int(base)`: the whole text as a number written in `base` (2 to
// 36, letters in either case), an optional sign first.
bool destrier_string_to_int_in(String *string, int64_t base, int64_t *out) {
    check_base("to_int", base);
    return int_from_digits_in(string->bytes, string->length, (int)base, out);
}

// `number.to_string_in(base)`: the digits of the number in `base` (2 to
// 36), letters in lower case, `-` first for a negative number.
String *destrier_int_to_string_in(int64_t word, int64_t base) {
    check_base("to_string_in", base);
    Magnitude number;
    magnitude_of(word, &number);
    int64_t length = number.length;
    uint32_t *rest = scratch(length);
    memcpy(rest, number.limbs, (size_t)length * sizeof(uint32_t));
    // At most 32 digits a limb (base 2), a sign, and a lone zero.
    char *digits = allocate_bytes((size_t)length * 32 + 2);
    size_t count = 0;
    while (length > 0) {
        uint64_t carry = 0;
        for (int64_t index = length - 1; index >= 0; index--) {
            uint64_t current = (carry << 32) | rest[index];
            rest[index] = (uint32_t)(current / (uint64_t)base);
            carry = current % (uint64_t)base;
        }
        while (length > 0 && rest[length - 1] == 0) {
            length--;
        }
        digits[count++] = "0123456789abcdefghijklmnopqrstuvwxyz"[carry];
    }
    if (count == 0) {
        digits[count++] = '0';
    }
    if (number.negative) {
        digits[count++] = '-';
    }
    for (size_t i = 0; i < count / 2; i++) {
        char swap = digits[i];
        digits[i] = digits[count - 1 - i];
        digits[count - 1 - i] = swap;
    }
    String *text = destrier_string_new(digits, (int64_t)count);
    free(digits);
    free(rest);
    return text;
}

double destrier_int_to_float(int64_t word) {
    if (is_small(word)) {
        return (double)small_value(word);
    }
    BigInt *big = big_of(word);
    double value = 0;
    for (int64_t index = big->length - 1; index >= 0; index--) {
        value = value * 4294967296.0 + big->limbs[index];
    }
    return big->negative ? -value : value;
}

// Truncates toward zero. Infinity and NaN, which are no number, give 0.
int64_t destrier_float_to_int(double value) {
    if (value != value || value == INFINITY || value == -INFINITY) {
        return small_word(0);
    }
    value = trunc(value);
    if (value >= (double)SMALL_MIN && value <= (double)SMALL_MAX) {
        return small_word((int64_t)value);
    }
    bool negative = value < 0;
    double size = negative ? -value : value;
    int exponent;
    frexp(size, &exponent);
    int64_t length = exponent / 32 + 1;
    uint32_t *limbs = scratch(length);
    for (int64_t index = length - 1; index >= 0; index--) {
        double unit = ldexp(1.0, (int)(index * 32));
        double limb = floor(size / unit);
        limbs[index] = (uint32_t)limb;
        size -= limb * unit;
    }
    int64_t result = make_int(negative, limbs, length);
    free(limbs);
    return result;
}

// The text of a `FloatError`: the value is infinity or NaN.
String *destrier_float_error_text(double value) {
    const char *message = value != value  ? "NaN has no Int value"
                          : value > 0     ? "infinity has no Int value"
                                          : "negative infinity has no Int value";
    return destrier_string_new(message, (int64_t)strlen(message));
}

// The text of a `KeyError`, from the key's text.
String *destrier_key_error_text(String *key) {
    const char *prefix = "key not found: ";
    size_t prefix_length = strlen(prefix);
    String *text = destrier_allocate((int64_t)sizeof(String) + (int64_t)prefix_length + key->length + 1, NULL);
    text->length = (int64_t)prefix_length + key->length;
    memcpy(text->bytes, prefix, prefix_length);
    memcpy(text->bytes + prefix_length, key->bytes, (size_t)key->length);
    text->bytes[text->length] = '\0';
    return text;
}

// The text of an `IndexError`; both are Int words.
String *destrier_index_error_text(int64_t index, int64_t length) {
    String *index_text = destrier_int_to_string(index);
    String *length_text = destrier_int_to_string(length);
    size_t size = (size_t)(index_text->length + length_text->length) + 64;
    char *message = allocate_bytes(size);
    int written = snprintf(message, size, "index %s is out of bounds for a list of length %s",
                           index_text->bytes, length_text->bytes);
    String *text = destrier_string_new(message, written);
    free(message);
    destrier_release(index_text);
    destrier_release(length_text);
    return text;
}

// An Int that is an index or a count: -1 when it does not fit in 63 bits.
static int64_t int_as_count(int64_t word) {
    return is_small(word) ? small_value(word) : -1;
}

// ----- Reading decimal numbers -----

// Whether `text` starts with eight decimal digits, and their value (read
// eight at a time, as fast_float does).
static inline bool eight_digits(const char *text) {
    uint64_t value;
    memcpy(&value, text, 8);
    return ((value & UINT64_C(0xF0F0F0F0F0F0F0F0)) |
            (((value + UINT64_C(0x0606060606060606)) & UINT64_C(0xF0F0F0F0F0F0F0F0)) >> 4)) ==
           UINT64_C(0x3333333333333333);
}

static inline uint64_t eight_digits_value(const char *text) {
    uint64_t value;
    memcpy(&value, text, 8);
#if defined(__BYTE_ORDER__) && __BYTE_ORDER__ == __ORDER_BIG_ENDIAN__
    value = __builtin_bswap64(value);
#endif
    value -= UINT64_C(0x3030303030303030);
    value = value * 10 + (value >> 8);
    value = (((value & UINT64_C(0x000000FF000000FF)) * UINT64_C(0x000F424000000064)) +
             (((value >> 16) & UINT64_C(0x000000FF000000FF)) * UINT64_C(0x0000271000000001))) >>
            32;
    return value;
}

// Reads the digits at `*at` into `*mantissa` (at most 19 significant
// digits in all, counted by `*digits`); their count, or -1 past 19.
static inline int decimal_digits(const char *text, size_t length, size_t *at,
                                 uint64_t *mantissa, int *digits) {
    int count = 0;
    while (*at + 8 <= length && *digits + 8 <= 19 && eight_digits(text + *at)) {
        *mantissa = *mantissa * 100000000 + eight_digits_value(text + *at);
        *digits += 8;
        *at += 8;
        count += 8;
    }
    while (*at < length && text[*at] >= '0' && text[*at] <= '9') {
        if (*digits == 19) {
            return -1;
        }
        *mantissa = *mantissa * 10 + (uint64_t)(text[*at] - '0');
        (*digits)++;
        (*at)++;
        count++;
    }
    return count;
}

#ifdef __SIZEOF_INT128__
// `mantissa` (not 0) divided by 10^places, places from 1 to 19, rounded as
// `strtod` rounds. It is multiplied by 10^-places, known as its top 64 bits
// rounded down: the product's top 64 bits are short of the quotient's by
// less than 3, which decides the rounding unless they fall next to a half.
// False then.
static inline bool decimal_quotient(uint64_t mantissa, int places, double *out) {
    // tenths[k] = 10^-k * 2^(64 + lifts[k]), rounded down.
    static const uint64_t tenths[] = {
        0,
        0xCCCCCCCCCCCCCCCC, 0xA3D70A3D70A3D70A, 0x83126E978D4FDF3B, 0xD1B71758E219652B,
        0xA7C5AC471B478423, 0x8637BD05AF6C69B5, 0xD6BF94D5E57A42BC, 0xABCC77118461CEFC,
        0x89705F4136B4A597, 0xDBE6FECEBDEDD5BE, 0xAFEBFF0BCB24AAFE, 0x8CBCCC096F5088CB,
        0xE12E13424BB40E13, 0xB424DC35095CD80F, 0x901D7CF73AB0ACD9, 0xE69594BEC44DE15B,
        0xB877AA3236A4B449, 0x9392EE8E921D5D07, 0xEC1E4A7DB69561A5};
    static const uint8_t lifts[] = {0,  3,  6,  9,  13, 16, 19, 23, 26, 29,
                                    33, 36, 39, 43, 46, 49, 53, 56, 59, 63};
    int spare = __builtin_clzll(mantissa);
    unsigned __int128 product = (unsigned __int128)(mantissa << spare) * tenths[places];
    // In [2^126, 2^128), brought to [2^127, 2^128).
    int over = (product >> 127) != 0 ? 0 : 1;
    product <<= over;
    uint64_t top = (uint64_t)(product >> 64);
    uint64_t low = top & 0x7FF;
    if (low >= 0x3FE && low <= 0x400) {
        return false;
    }
    // top * 2^-(lift + spare + over), rounded to 53 bits.
    uint64_t kept = (top >> 11) + (low > 0x400);
    int power = 11 - (lifts[places] + spare + over);
    if (kept == (UINT64_C(1) << 53)) {
        kept >>= 1;
        power++;
    }
    uint64_t bits = ((uint64_t)(1023 + 52 + power) << 52) | (kept & ((UINT64_C(1) << 52) - 1));
    memcpy(out, &bits, sizeof *out);
    return true;
}
#endif

// A number at the start of a vector's text, read exactly as `strtod`
// reads it, faster for the plain decimals the runtime writes
// (`-0.22899999999999998`, `3`, `1.5e-7`):
// `[-]digits[.digits][e[+-]digits]`, at most 19 significant digits,
// written as a whole number below 2^64 or as one divided by 10^k,
// k <= 19. The quotient is worked out with 128-bit integers and rounded
// to nearest, ties to even, as `strtod` rounds. `*used`: the characters
// read. False when the text is not of that shape: the caller reads it
// with `strtod` then.
static bool vector_decimal(const char *text, size_t length, size_t *used, double *out) {
#ifdef __SIZEOF_INT128__
    static const uint64_t powers[] = {1,
                                      10,
                                      100,
                                      1000,
                                      10000,
                                      100000,
                                      1000000,
                                      10000000,
                                      100000000,
                                      1000000000,
                                      10000000000,
                                      100000000000,
                                      1000000000000,
                                      10000000000000,
                                      100000000000000,
                                      1000000000000000,
                                      10000000000000000,
                                      100000000000000000,
                                      1000000000000000000,
                                      10000000000000000000u};
    size_t at = 0;
    bool negative = false;
    if (at < length && (text[at] == '-' || text[at] == '+')) {
        negative = text[at] == '-';
        at++;
    }
    uint64_t mantissa = 0;
    int digits = 0;    // significant digits in `mantissa`
    int exponent = 0;  // of ten
    size_t start = at;
    while (at < length && text[at] == '0') {
        at++;
    }
    int whole = decimal_digits(text, length, &at, &mantissa, &digits);
    if (whole < 0) {
        return false;
    }
    bool any = at > start;
    if (at < length && text[at] == '.') {
        at++;
        size_t fraction = at;
        if (mantissa == 0) {
            while (at < length && text[at] == '0') {
                at++;
                exponent--;
            }
        }
        int count = decimal_digits(text, length, &at, &mantissa, &digits);
        if (count < 0) {
            return false;
        }
        exponent -= count;
        any = any || at > fraction;
    }
    if (!any) {
        return false;
    }
    if (at < length && (text[at] == 'e' || text[at] == 'E')) {
        at++;
        bool down = false;
        if (at < length && (text[at] == '-' || text[at] == '+')) {
            down = text[at] == '-';
            at++;
        }
        if (at >= length || text[at] < '0' || text[at] > '9') {
            return false;
        }
        int power = 0;
        while (at < length && text[at] >= '0' && text[at] <= '9') {
            if (power > 10000) {
                return false;
            }
            power = power * 10 + (text[at] - '0');
            at++;
        }
        exponent += down ? -power : power;
    }
    double value;
    if (mantissa == 0) {
        value = 0;
    } else if (exponent >= 0) {
        // A whole number: exact below 2^64, then rounded once by the
        // conversion.
        if (exponent > 19 || mantissa > UINT64_MAX / powers[exponent]) {
            return false;
        }
        value = (double)(mantissa * powers[exponent]);
    } else if (exponent >= -22 && mantissa <= (UINT64_C(1) << 53)) {
        // Both exact as doubles: one division, rounded as IEEE 754 rounds.
        static const double tens[] = {1e0,  1e1,  1e2,  1e3,  1e4,  1e5,  1e6,  1e7,
                                      1e8,  1e9,  1e10, 1e11, 1e12, 1e13, 1e14, 1e15,
                                      1e16, 1e17, 1e18, 1e19, 1e20, 1e21, 1e22};
        value = (double)mantissa / tens[-exponent];
    } else if (exponent >= -19) {
        // The division (128 bits wide, several times slower) settles those
        // that fall next to a half.
        if (decimal_quotient(mantissa, -exponent, &value)) {
            *out = negative ? -value : value;
            *used = at;
            return true;
        }
        uint64_t divisor = powers[-exponent];
        // The quotient (mantissa << shift) / divisor in [2^63, 2^64).
        int shift = 63 + (64 - __builtin_clzll(divisor)) - (64 - __builtin_clzll(mantissa));
        if (shift < 0) {
            shift = 0;
        }
        unsigned __int128 numerator = (unsigned __int128)mantissa << shift;
        unsigned __int128 quotient = numerator / divisor;
        while (quotient < ((unsigned __int128)1 << 63)) {
            shift++;
            numerator <<= 1;
            quotient = numerator / divisor;
        }
        while (quotient >= ((unsigned __int128)1 << 64)) {
            shift--;
            numerator >>= 1;
            quotient = numerator / divisor;
        }
        bool sticky = numerator - quotient * divisor != 0;
        uint64_t kept = (uint64_t)quotient >> 11;
        uint64_t rest = (uint64_t)quotient & 0x7FF;
        if (rest > 0x400 || (rest == 0x400 && (sticky || (kept & 1) != 0))) {
            kept++;
        }
        // kept * 2^(11 - shift), a normal number (at least 10^-19).
        int power = 11 - shift;
        if (kept == (UINT64_C(1) << 53)) {
            kept >>= 1;
            power++;
        }
        uint64_t bits =
            ((uint64_t)(1023 + 52 + power) << 52) | (kept & ((UINT64_C(1) << 52) - 1));
        memcpy(&value, &bits, sizeof value);
    } else {
        return false;
    }
    *out = negative ? -value : value;
    *used = at;
    return true;
#else
    (void)text;
    (void)length;
    (void)used;
    (void)out;
    return false;
#endif
}

// The number `length` characters write, which a zero ends.
static bool float_from_text(const char *text, size_t length, double *out) {
    if (length == 0 || text[0] == ' ' || text[0] == '\t' || text[0] == '\n') {
        return false;
    }
    // Plain decimals (`-0.22899999999999998`, `3`, `1.5e-7`) are read
    // without strtod, giving the same double; the rest with it.
    size_t used = 0;
    double value;
    if (vector_decimal(text, length, &used, &value) && used == length) {
        *out = value;
        return true;
    }
    char *end = NULL;
    errno = 0;
    value = strtod(text, &end);
    if (end != text + length || errno == ERANGE) {
        return false;
    }
    *out = value;
    return true;
}

bool destrier_string_to_float(String *string, double *out) {
    return float_from_text(string->bytes, (size_t)string->length, out);
}

// ----- Console and files -----------------------------------------------------

// ----- Atomic groups -----------------------------------------------------------
//
// `atomic { ... }` runs its body with a group: files it writes go to a
// temporary file next to the target, and what it prints is held. When the
// body succeeds the temporary files are renamed into place and the text is
// printed; when it fails they are removed and the text dropped. Groups nest:
// an inner group that succeeds hands what it holds to the outer one. A body
// runs on one thread (blocks inside it are not split over the pool), so the
// group is per thread.

typedef struct Staged {
    char *target;
    char *normalized;
    char *temporary;
    // Deleted inside the group: the temporary file does not exist, and
    // the target is removed when the outermost group succeeds.
    bool deleted;
    struct Staged *next;
} Staged;

typedef struct HeldLog {
    // The file the line is appended to; NULL for standard error.
    char *path;
    char *text;
    size_t length;
    struct HeldLog *next;
} HeldLog;

typedef struct Group {
    struct Group *parent;
    Staged *files;
    // Folders the group created, removed again (when empty) if it fails.
    char **folders;
    size_t folder_count;
    // Folders the group deleted with everything in them (`delete_folder`),
    // removed when the outermost group succeeds.
    char **deleted_folders;
    size_t deleted_folder_count;
    char *printed;
    size_t printed_length;
    size_t printed_capacity;
    // Log lines for a file, held like printed text (lines for standard
    // output and standard error go with it, in `printed`).
    struct HeldLog *logs;
    // Database transactions and savepoints the group opened (sql.c).
    void *transactions;
    // The databases the group's block may write, by name, each followed by
    // a line break, or "*" when the compiler cannot tell (a literal string).
    const String *writes;
    // What the group read from and wrote to stores (`store` declarations),
    // in order: the writes are made when the outermost group succeeds, if
    // nothing it read has changed since (see "Stores").
    struct StoreRead *store_reads;
    struct StoreChange *store_changes;
    struct StoreChange **store_changes_end;
    // Set while the outermost group holds the stores' lock between checking
    // what it read and making its writes.
    bool stores_locked;
    // The outermost group's place among those writing to stores (see
    // "Running alone" under "Stores"): counted as writing, running alone,
    // or bound to run again because one runs alone.
    bool store_writer;
    bool store_alone;
    bool store_doomed;
} Group;

static void log_put(const char *path, const char *text, size_t length);
static void log_pass_on(Group *group);
static void log_drop(Group *group);

static _Thread_local Group *current_group = NULL;

// Set when a statement of the thread's outermost atomic group fails because
// its transaction conflicts with another (Postgres SQLSTATE 40001 or
// 40P01): the group's block then runs again, up to ATOMIC_TRIES times.
static _Thread_local bool atomic_conflict = false;
#define ATOMIC_TRIES 5
// The tries of a group whose Redis keys other clients changed (redis.c).
#define REDIS_TRIES 100
// Set while an outermost group runs again after a conflict: its Postgres
// transaction then runs alone (sql.c), so that it cannot conflict again.
static _Thread_local bool atomic_retrying = false;

// ----- Stores --------------------------------------------------------------------
//
// A `store Visits: Int (limit = 1000)` declaration keeps values of one type
// by text key, in the program's memory, shared by everything that runs
// (every request of a server). Values never change, so a store holds the
// objects themselves, counted: `get` hands out another reference.
//
// Outside any atomic group, `put` and `forget` happen at once, and `change`
// is a compare-and-swap of the object the step started from (the generated
// code tries again when another write came first). Inside a group (every
// request handler is one), reads see the group's own writes first, and the
// writes are held: when the outermost group succeeds, it checks under the
// stores' lock that every key it read still holds the very object it read
// (or still none); if so it makes its writes, else the group runs again,
// like a database transaction that conflicted. A group that wrote nothing
// to stores checks nothing.
//
// Each store keeps its keys in a hash table and in the order they were
// last used, so that a store with a limit drops the least recently used
// key when a new one would go over it. A key past its expiry counts as
// absent and is removed when met, and now and then by a sweep.

typedef struct StoreEntry {
    char *key;
    size_t key_length;
    uint64_t hash;
    void *value;
    // Monotonic nanoseconds after which the key is gone; 0 for never.
    int64_t expires;
    struct StoreEntry *next_in_bucket;
    // Most recently used first.
    struct StoreEntry *newer;
    struct StoreEntry *older;
} StoreEntry;

typedef struct Store {
    char *name;
    int64_t limit;  // 0 for none
    StoreEntry **buckets;
    size_t bucket_count;
    size_t count;
    StoreEntry *newest;
    StoreEntry *oldest;
    uint64_t writes;
    // Whether a key was ever written with an expiry: else there is nothing
    // to look for among the keys.
    bool expires;
    struct Store *next;
} Store;

typedef struct StoreRead {
    Store *store;
    // The object read (counted), or NULL for none.
    void *value;
    struct StoreRead *next;
    size_t key_length;
    char key[];
} StoreRead;

typedef struct StoreChange {
    Store *store;
    // The new object (counted), or NULL for a `forget`.
    void *value;
    // As in StoreEntry; -1 keeps the expiry the key has.
    int64_t expires;
    struct StoreChange *next;
    size_t key_length;
    char key[];
} StoreChange;

// One lock for every store: held only for a lookup or a few writes, and
// while an outermost group checks its reads and makes its writes.
// Held so shortly that a thread meeting another waits awake for a moment
// (glibc) before it sleeps: sleeping and being woken cost more than the
// whole wait.
#ifdef PTHREAD_ADAPTIVE_MUTEX_INITIALIZER_NP
static pthread_mutex_t stores_lock = PTHREAD_ADAPTIVE_MUTEX_INITIALIZER_NP;
#else
static pthread_mutex_t stores_lock = PTHREAD_MUTEX_INITIALIZER;
#endif
static Store *stores = NULL;

// Running alone. Many requests changing one key (a counter every request
// bumps) can keep meeting: each check finds that another wrote first, and
// a request could run again and again until it gave up (a panic, a 500
// and a closed connection). So a group that ran again STORE_TRIES times
// because of the stores runs alone, as a database transaction does after a
// conflict: it waits, before it begins, for those writing to stores to
// end, and while it runs no other group's store writes are made. A group
// that comes to write to a store meanwhile goes on, but runs again at its
// end (and first waits for the one alone, holding nothing). A group running
// alone meets nobody, so it gets through on its next try. The tries before
// that are not alone, as waiting for the others and making them run again
// costs more than meeting now and then. Groups that only read stores never
// run again because of them and take no part in this.
#define STORE_TRIES 2
static pthread_mutex_t stores_alone_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t stores_alone_changed = PTHREAD_COND_INITIALIZER;
// Outermost groups that wrote to a store and have not ended, plus
// STORES_ALONE while a group runs alone (or waits for the writers to end,
// to). Set and cleared with the lock held; writers come and go without it.
#define STORES_ALONE ((int64_t)1 << 62)
static _Atomic int64_t stores_writers = 0;
// Set when the thread's outermost group runs again because of the stores:
// whether its next try waits for a group running alone, or runs alone.
static _Thread_local enum { STORES_FREELY, STORES_AFTER, STORES_BY_ITSELF } store_next_try;

static Group *outermost_group(Group *group) {
    while (group->parent != NULL) {
        group = group->parent;
    }
    return group;
}

// The start of a thread's outermost group: alone, after tries that met
// others on the stores.
static void store_group_begin(Group *group) {
    if (store_next_try == STORES_FREELY) {
        return;
    }
    bool alone = store_next_try == STORES_BY_ITSELF;
    store_next_try = STORES_FREELY;
    if (!alone && atomic_load(&stores_writers) < STORES_ALONE) {
        return;
    }
    pthread_mutex_lock(&stores_alone_lock);
    while (atomic_load(&stores_writers) >= STORES_ALONE) {
        pthread_cond_wait(&stores_alone_changed, &stores_alone_lock);
    }
    if (alone) {
        atomic_fetch_add(&stores_writers, STORES_ALONE);
        while (atomic_load(&stores_writers) != STORES_ALONE) {
            pthread_cond_wait(&stores_alone_changed, &stores_alone_lock);
        }
        group->store_alone = true;
    }
    pthread_mutex_unlock(&stores_alone_lock);
}

// One writer fewer: a group about to run alone may wait for that.
static void store_writer_leaves(void) {
    if (atomic_fetch_sub(&stores_writers, 1) > STORES_ALONE) {
        pthread_mutex_lock(&stores_alone_lock);
        pthread_cond_broadcast(&stores_alone_changed);
        pthread_mutex_unlock(&stores_alone_lock);
    }
}

// A group writes to a store: it counts as writing, unless one runs alone,
// in which case it will run again.
static void store_group_writes(Group *group) {
    Group *outermost = outermost_group(group);
    if (outermost->store_writer || outermost->store_alone || outermost->store_doomed) {
        return;
    }
    if (atomic_fetch_add(&stores_writers, 1) >= STORES_ALONE) {
        store_writer_leaves();
        outermost->store_doomed = true;
    } else {
        outermost->store_writer = true;
    }
}

// The thread's outermost group ended (its writes made or dropped).
static void store_group_leave(Group *group) {
    if (group->store_writer) {
        store_writer_leaves();
        group->store_writer = false;
    }
    if (group->store_alone) {
        pthread_mutex_lock(&stores_alone_lock);
        atomic_fetch_sub(&stores_writers, STORES_ALONE);
        pthread_cond_broadcast(&stores_alone_changed);
        pthread_mutex_unlock(&stores_alone_lock);
        group->store_alone = false;
    }
}

static int64_t store_clock(void) {
    struct timespec time;
    clock_gettime(CLOCK_MONOTONIC, &time);
    return (int64_t)time.tv_sec * 1000000000 + time.tv_nsec;
}

static uint64_t store_hash(const char *key, size_t length) {
    uint64_t hash = 1469598103934665603ULL;
    for (size_t index = 0; index < length; index++) {
        hash = (hash ^ (unsigned char)key[index]) * 1099511628211ULL;
    }
    return hash;
}

// A number the generated code gives as an Int: a limit, or an expiry in
// nanoseconds. A big one counts as very large.
static int64_t store_number(int64_t word) {
    if (is_small(word)) {
        return small_value(word);
    }
    return INT64_MAX / 4;
}

// The store of that name, made on first use. With the lock held.
static Store *store_named(const String *name, int64_t limit) {
    for (Store *store = stores; store != NULL; store = store->next) {
        if (strcmp(store->name, name->bytes) == 0) {
            return store;
        }
    }
    Store *store = allocate_bytes(sizeof(Store));
    memset(store, 0, sizeof *store);
    store->name = copy_text(name->bytes);
    int64_t most = store_number(limit);
    store->limit = most > 0 ? most : 0;
    store->bucket_count = 64;
    store->buckets = allocate_bytes(store->bucket_count * sizeof(StoreEntry *));
    memset(store->buckets, 0, store->bucket_count * sizeof(StoreEntry *));
    store->next = stores;
    stores = store;
    return store;
}

static void store_unlink_order(Store *store, StoreEntry *entry) {
    if (entry->newer != NULL) {
        entry->newer->older = entry->older;
    } else {
        store->newest = entry->older;
    }
    if (entry->older != NULL) {
        entry->older->newer = entry->newer;
    } else {
        store->oldest = entry->newer;
    }
    entry->newer = entry->older = NULL;
}

static void store_mark_used(Store *store, StoreEntry *entry) {
    if (store->newest == entry) {
        return;
    }
    if (entry->newer != NULL || entry->older != NULL || store->oldest == entry) {
        store_unlink_order(store, entry);
    }
    entry->older = store->newest;
    if (store->newest != NULL) {
        store->newest->newer = entry;
    }
    store->newest = entry;
    if (store->oldest == NULL) {
        store->oldest = entry;
    }
}

static void store_remove(Store *store, StoreEntry *entry) {
    StoreEntry **link = &store->buckets[entry->hash % store->bucket_count];
    while (*link != entry) {
        link = &(*link)->next_in_bucket;
    }
    *link = entry->next_in_bucket;
    store_unlink_order(store, entry);
    store->count--;
    destrier_release(entry->value);
    free(entry->key);
    free(entry);
}

// Reads the clock only for a key that can expire.
static bool store_expired(const StoreEntry *entry) {
    return entry->expires != 0 && entry->expires <= store_clock();
}

// The live entry of a key, or NULL; removes it when it has expired.
static StoreEntry *store_find(Store *store, const char *key, size_t length) {
    uint64_t hash = store_hash(key, length);
    for (StoreEntry *entry = store->buckets[hash % store->bucket_count]; entry != NULL;
         entry = entry->next_in_bucket) {
        if (entry->hash == hash && entry->key_length == length &&
            memcmp(entry->key, key, length) == 0) {
            if (store_expired(entry)) {
                store_remove(store, entry);
                return NULL;
            }
            return entry;
        }
    }
    return NULL;
}

static void store_grow(Store *store) {
    size_t count = store->bucket_count * 2;
    StoreEntry **buckets = allocate_bytes(count * sizeof(StoreEntry *));
    memset(buckets, 0, count * sizeof(StoreEntry *));
    for (size_t index = 0; index < store->bucket_count; index++) {
        StoreEntry *entry = store->buckets[index];
        while (entry != NULL) {
            StoreEntry *next = entry->next_in_bucket;
            entry->next_in_bucket = buckets[entry->hash % count];
            buckets[entry->hash % count] = entry;
            entry = next;
        }
    }
    free(store->buckets);
    store->buckets = buckets;
    store->bucket_count = count;
}

// Removes every expired key: once in a while, as writes go by.
static void store_sweep(Store *store) {
    if (!store->expires) {
        return;
    }
    int64_t clock = store_clock();
    StoreEntry *entry = store->oldest;
    while (entry != NULL) {
        StoreEntry *newer = entry->newer;
        if (entry->expires != 0 && entry->expires <= clock) {
            store_remove(store, entry);
        }
        entry = newer;
    }
}

// Writes `value` (taking its reference; NULL forgets the key). With the
// lock held.
static void store_write(Store *store, const char *key, size_t length, void *value,
                        int64_t expires) {
    if (expires > 0) {
        store->expires = true;
    }
    if (++store->writes % 4096 == 0) {
        store_sweep(store);
    }
    StoreEntry *entry = store_find(store, key, length);
    if (value == NULL) {
        if (entry != NULL) {
            store_remove(store, entry);
        }
        return;
    }
    if (entry != NULL) {
        destrier_release(entry->value);
        entry->value = value;
        if (expires >= 0) {
            entry->expires = expires;
        }
        store_mark_used(store, entry);
        return;
    }
    if (store->limit > 0 && store->count >= (size_t)store->limit) {
        // Expired keys go first, then the least recently used.
        store_sweep(store);
        while (store->count >= (size_t)store->limit && store->oldest != NULL) {
            store_remove(store, store->oldest);
        }
    }
    if (store->count + 1 > store->bucket_count) {
        store_grow(store);
    }
    entry = allocate_bytes(sizeof(StoreEntry));
    memset(entry, 0, sizeof *entry);
    entry->key = allocate_bytes(length + 1);
    memcpy(entry->key, key, length);
    entry->key[length] = '\0';
    entry->key_length = length;
    entry->hash = store_hash(key, length);
    entry->value = value;
    entry->expires = expires > 0 ? expires : 0;
    size_t bucket = entry->hash % store->bucket_count;
    entry->next_in_bucket = store->buckets[bucket];
    store->buckets[bucket] = entry;
    store->count++;
    store_mark_used(store, entry);
}

// An expiry in nanoseconds from now (an Int: -1 for none, -2 to keep the
// key's) as a deadline on the store's clock: 0 for none, -1 to keep.
static int64_t store_deadline(int64_t word) {
    int64_t nanoseconds = store_number(word);
    if (nanoseconds == -2) {
        return -1;
    }
    if (nanoseconds < 0) {
        return 0;
    }
    if (nanoseconds > INT64_MAX / 4) {
        nanoseconds = INT64_MAX / 4;
    }
    return store_clock() + nanoseconds;
}

static bool store_same_key(const char *key, size_t length, const char *other,
                           size_t other_length) {
    return length == other_length && memcmp(key, other, length) == 0;
}

// Lets go of every stored value, when the script ends.
static void stores_clear(void) {
    pthread_mutex_lock(&stores_lock);
    for (Store *store = stores; store != NULL; store = store->next) {
        while (store->oldest != NULL) {
            store_remove(store, store->oldest);
        }
    }
    pthread_mutex_unlock(&stores_lock);
}

// The group's own latest write to a key, its own or an enclosing group's.
static StoreChange *store_group_change(Group *group, Store *store, const String *key) {
    StoreChange *found = NULL;
    for (Group *level = group; level != NULL && found == NULL; level = level->parent) {
        for (StoreChange *change = level->store_changes; change != NULL; change = change->next) {
            if (change->store == store &&
                store_same_key(change->key, change->key_length, key->bytes, (size_t)key->length)) {
                found = change;
            }
        }
    }
    return found;
}

static bool store_group_has_read(Group *group, Store *store, const String *key) {
    for (Group *level = group; level != NULL; level = level->parent) {
        for (StoreRead *read = level->store_reads; read != NULL; read = read->next) {
            if (read->store == store &&
                store_same_key(read->key, read->key_length, key->bytes, (size_t)key->length)) {
                return true;
            }
        }
    }
    return false;
}

static void store_group_add_change(Group *group, Store *store, const String *key, void *value,
                                   int64_t expires) {
    store_group_writes(group);
    StoreChange *change = allocate_bytes(sizeof(StoreChange) + (size_t)key->length + 1);
    change->store = store;
    memcpy(change->key, key->bytes, (size_t)key->length + 1);
    change->key_length = (size_t)key->length;
    change->value = value;
    change->expires = expires;
    change->next = NULL;
    if (group->store_changes_end == NULL) {
        group->store_changes_end = &group->store_changes;
    }
    *group->store_changes_end = change;
    group->store_changes_end = &change->next;
}

// `get`: the object under the key (another reference), or NULL.
void *destrier_store_get(String *name, int64_t limit, String *key) {
    Group *group = current_group;
    if (group != NULL) {
        // One turn of the lock: the group's own changes are its thread's.
        pthread_mutex_lock(&stores_lock);
        Store *store = store_named(name, limit);
        StoreChange *change = store_group_change(group, store, key);
        if (change != NULL) {
            pthread_mutex_unlock(&stores_lock);
            destrier_retain(change->value);
            return change->value;
        }
        StoreEntry *entry = store_find(store, key->bytes, (size_t)key->length);
        void *value = entry == NULL ? NULL : entry->value;
        if (entry != NULL) {
            store_mark_used(store, entry);
        }
        destrier_retain(value);
        pthread_mutex_unlock(&stores_lock);
        if (!store_group_has_read(group, store, key)) {
            StoreRead *read = allocate_bytes(sizeof(StoreRead) + (size_t)key->length + 1);
            read->store = store;
            memcpy(read->key, key->bytes, (size_t)key->length + 1);
            read->key_length = (size_t)key->length;
            read->value = value;
            destrier_retain(value);
            read->next = group->store_reads;
            group->store_reads = read;
        }
        return value;
    }
    pthread_mutex_lock(&stores_lock);
    Store *store = store_named(name, limit);
    StoreEntry *entry = store_find(store, key->bytes, (size_t)key->length);
    void *value = NULL;
    if (entry != NULL) {
        value = entry->value;
        destrier_retain(value);
        store_mark_used(store, entry);
    }
    pthread_mutex_unlock(&stores_lock);
    return value;
}

// `put` (value: an object, whose reference the store takes) and `forget`
// (value NULL). `nanoseconds`: the expiry from now (see store_deadline).
void destrier_store_put(String *name, int64_t limit, String *key, void *value,
                        int64_t nanoseconds) {
    int64_t expires = store_deadline(nanoseconds);
    pthread_mutex_lock(&stores_lock);
    Store *store = store_named(name, limit);
    if (current_group != NULL) {
        pthread_mutex_unlock(&stores_lock);
        store_group_add_change(current_group, store, key, value, expires);
        return;
    }
    store_write(store, key->bytes, (size_t)key->length, value, expires);
    pthread_mutex_unlock(&stores_lock);
}

// `change`'s last step: writes `value` (taking its reference) if the key
// still holds `expected` (borrowed; NULL for none), and gives whether it
// did. Inside a group the write is held, and the check is made when the
// outermost group succeeds.
bool destrier_store_swap(String *name, int64_t limit, String *key, void *expected, void *value,
                         int64_t nanoseconds) {
    int64_t expires = store_deadline(nanoseconds);
    pthread_mutex_lock(&stores_lock);
    Store *store = store_named(name, limit);
    if (current_group != NULL) {
        pthread_mutex_unlock(&stores_lock);
        store_group_add_change(current_group, store, key, value, expires);
        return true;
    }
    StoreEntry *entry = store_find(store, key->bytes, (size_t)key->length);
    void *current = entry == NULL ? NULL : entry->value;
    bool same = current == expected;
    if (same) {
        store_write(store, key->bytes, (size_t)key->length, value, expires);
    }
    pthread_mutex_unlock(&stores_lock);
    if (!same) {
        destrier_release(value);
    }
    return same;
}

static void store_free_reads(StoreRead *read) {
    while (read != NULL) {
        StoreRead *next = read->next;
        destrier_release(read->value);
        free(read);
        read = next;
    }
}

static void store_free_changes(StoreChange *change) {
    while (change != NULL) {
        StoreChange *next = change->next;
        destrier_release(change->value);
        free(change);
        change = next;
    }
}

// Before the outermost group commits: when it wrote to stores, takes the
// stores' lock and checks that every key it read holds what it read. Gives
// true on a conflict (the lock is then let go).
static bool store_group_prepare(Group *group) {
    if (group->store_changes == NULL) {
        return false;
    }
    if (group->store_doomed) {
        return true;
    }
    pthread_mutex_lock(&stores_lock);
    for (StoreRead *read = group->store_reads; read != NULL; read = read->next) {
        StoreEntry *entry = store_find(read->store, read->key, read->key_length);
        void *current = entry == NULL ? NULL : entry->value;
        if (current != read->value) {
            pthread_mutex_unlock(&stores_lock);
            return true;
        }
    }
    group->stores_locked = true;
    return false;
}

// The group succeeded: an inner group hands its reads and writes to its
// parent; the outermost makes its writes.
static void store_group_done(Group *group, Group *parent) {
    if (parent != NULL) {
        if (group->store_changes != NULL) {
            if (parent->store_changes_end == NULL) {
                parent->store_changes_end = &parent->store_changes;
            }
            *parent->store_changes_end = group->store_changes;
            parent->store_changes_end = group->store_changes_end;
        }
        StoreRead *read = group->store_reads;
        while (read != NULL) {
            StoreRead *next = read->next;
            read->next = parent->store_reads;
            parent->store_reads = read;
            read = next;
        }
        return;
    }
    if (group->store_changes != NULL) {
        if (!group->stores_locked) {
            pthread_mutex_lock(&stores_lock);
        }
        StoreChange *change = group->store_changes;
        while (change != NULL) {
            StoreChange *next = change->next;
            store_write(change->store, change->key, change->key_length, change->value,
                        change->expires);
            free(change);
            change = next;
        }
        pthread_mutex_unlock(&stores_lock);
        group->stores_locked = false;
    }
    store_free_reads(group->store_reads);
    store_group_leave(group);
}

// The group failed: its writes are dropped.
static void store_group_abort(Group *group) {
    if (group->stores_locked) {
        pthread_mutex_unlock(&stores_lock);
        group->stores_locked = false;
    }
    store_free_changes(group->store_changes);
    store_free_reads(group->store_reads);
    if (group->parent == NULL) {
        store_group_leave(group);
    }
}


// Programs that use the `sql` module are built with sql.c, which ends the
// group's database transactions; other programs have none.
#ifdef DESTRIER_SQL
static bool sql_group_commit(Group *group);
static void sql_group_abort(Group *group);
#else
static bool sql_group_commit(Group *group) {
    (void)group;
    return false;
}
static void sql_group_abort(Group *group) {
    (void)group;
}
#endif
// Programs that use the `server` module are built with server.c, where the
// handlers of concurrent requests claim the files they write, in the order
// the requests arrived (see there), and publishes wait for the group to
// commit.
#ifdef DESTRIER_SERVER
static bool server_claim(const char *normalized);
static bool server_must_retry(void);
static void server_turn_done(void);
static void server_group_done(Group *group, Group *parent, bool committed);
#else
static bool server_claim(const char *normalized) {
    (void)normalized;
    return true;
}
static bool server_must_retry(void) {
    return false;
}
static void server_turn_done(void) {}
static void server_group_done(Group *group, Group *parent, bool committed) {
    (void)group;
    (void)parent;
    (void)committed;
}
#endif
// Programs that use the `mail` module are built with mail.c, where mail
// sent inside a group waits for the group to commit.
#ifdef DESTRIER_MAIL
static void mail_group_done(Group *group, Group *parent, bool committed);
#else
static void mail_group_done(Group *group, Group *parent, bool committed) {
    (void)group;
    (void)parent;
    (void)committed;
}
#endif
// Metrics changed inside a group count once it commits (observe.c).
#ifdef DESTRIER_OBSERVE
static void metric_group_done(Group *group, Group *parent, bool committed);
#else
static void metric_group_done(Group *group, Group *parent, bool committed) {
    (void)group;
    (void)parent;
    (void)committed;
}
#endif
// Programs that reach Redis are built with redis.c, where writes to Redis
// keys inside a group are held and sent when the outermost group commits.
#ifdef DESTRIER_REDIS
static bool redis_group_prepare(Group *group);
static bool redis_group_applied(void);
static void redis_group_done(Group *group, Group *parent, bool committed);
#else
static bool redis_group_prepare(Group *group) {
    (void)group;
    return false;
}
static bool redis_group_applied(void) {
    return false;
}
static void redis_group_done(Group *group, Group *parent, bool committed) {
    (void)group;
    (void)parent;
    (void)committed;
}
#endif
// What a file write gives when another request's claim on the file stands in
// the way: the group runs again.
#define CLAIM_CONFLICT "another request is writing this file; the handler runs again"
static char *normalized_path(const char *path);

// Temporary files not yet renamed or removed, removed at exit (a panic or a
// failure of the script leaves through `exit`).
static pthread_mutex_t temporaries_lock = PTHREAD_MUTEX_INITIALIZER;
static char **temporaries = NULL;
static size_t temporary_count = 0;
static size_t temporary_capacity = 0;
static _Atomic int64_t temporary_counter = 0;

static void remember_temporary(char *path) {
    pthread_mutex_lock(&temporaries_lock);
    if (temporary_count == temporary_capacity) {
        temporary_capacity = temporary_capacity == 0 ? 8 : temporary_capacity * 2;
        temporaries = realloc(temporaries, temporary_capacity * sizeof(char *));
        if (temporaries == NULL) {
            out_of_memory();
        }
    }
    temporaries[temporary_count++] = path;
    pthread_mutex_unlock(&temporaries_lock);
}

static void forget_temporary(const char *path) {
    pthread_mutex_lock(&temporaries_lock);
    for (size_t index = 0; index < temporary_count; index++) {
        if (temporaries[index] == path) {
            temporaries[index] = temporaries[--temporary_count];
            break;
        }
    }
    pthread_mutex_unlock(&temporaries_lock);
}

static void remove_temporaries(void) {
    pthread_mutex_lock(&temporaries_lock);
    for (size_t index = 0; index < temporary_count; index++) {
        unlink(temporaries[index]);
    }
    temporary_count = 0;
    pthread_mutex_unlock(&temporaries_lock);
}

#ifndef DESTRIER_WEB
// ----- Resources open in `with` blocks -----------------------------------------------
//
// The code of a `with` closes its resources when the block ends or is left.
// They are also kept in a list here, for the ways out that skip that code
// (spec item 306): a panic, `exit`, and a signal that stops the program
// (Ctrl-C, SIGTERM, a terminal that closes). Whoever takes a resource from
// the list closes it, once.
//
// A signal wakes a thread that waits for one from the first `with` on: it
// closes what is open, the last opened first, and lets the signal end the
// program as it would have. The other threads go on meanwhile, but one that
// comes to the end of a `with`, or of the program, waits there for the end.

typedef struct With {
    struct With *outer;  // opened before
    pthread_t thread;
    char *frame;  // about where the `with` is on its thread's stack
    void (*close)(void *value);
    bool closing;  // by the code of the `with` itself
    // The limit the block runs under: closing is not held to it.
    Limit *limit;
    _Alignas(16) char value[];
} With;

// How long the end of the program waits for the closes already running.
#define WITH_CLOSE_SECONDS 10

static void prepare_thread_stack(void);

static pthread_mutex_t with_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t with_changed = PTHREAD_COND_INITIALIZER;
static With *with_last = NULL;
static _Atomic bool with_leaving;
static bool with_watching = false;
// The thread that closes everything runs `close` functions, which may hold
// `with` blocks of their own.
static _Thread_local bool with_leaver;

static _Noreturn void with_wait_for_end(void) {
    for (;;) {
        sleep(1000);
    }
}

// Called with the lock.
static void with_unlink(With *entry) {
    With **place = &with_last;
    while (*place != entry) {
        place = &(*place)->outer;
    }
    *place = entry->outer;
}

// Closes a resource taken from the list. What was going on is over: its
// atomic group does not hold the effects of `close`, and a panic in it
// changes nothing.
static void with_run_close(With *entry) {
    Group *group = current_group;
    Limit *limit = current_limit;
    Boundary here;
    here.outer = boundary;
    here.stays = stays_here;
    current_group = NULL;
    current_limit = NULL;
    if (sigsetjmp(here.jump, 0) == 0) {
        boundary = &here;
        entry->close(entry->value);
    } else {
        free(panic_message);
        panic_message = NULL;
    }
    boundary = here.outer;
    current_group = group;
    current_limit = limit;
    free(entry);
}

// A panic leaves the frames of this thread below `above`: closes what their
// `with` blocks opened, before their values are gone.
static void with_abandon(char *above) {
    for (;;) {
        pthread_mutex_lock(&with_lock);
        With *entry = with_last;
        while (entry != NULL &&
               !(pthread_equal(entry->thread, pthread_self()) && entry->frame < above)) {
            entry = entry->outer;
        }
        if (entry == NULL) {
            pthread_mutex_unlock(&with_lock);
            return;
        }
        if (atomic_load(&with_leaving) && !with_leaver) {
            pthread_mutex_unlock(&with_lock);
            with_wait_for_end();
        }
        with_unlink(entry);
        pthread_mutex_unlock(&with_lock);
        if (entry->closing) {
            free(entry);
        } else {
            with_run_close(entry);
        }
    }
}

// The program ends: closes everything still open. A thread that comes here
// while another one does it waits for the end.
static void with_close_all(void) {
    if (with_leaver) {
        return;
    }
    if (atomic_exchange(&with_leaving, true)) {
        with_wait_for_end();
    }
    with_leaver = true;
    struct timespec limit;
    clock_gettime(CLOCK_REALTIME, &limit);
    limit.tv_sec += WITH_CLOSE_SECONDS;
    pthread_mutex_lock(&with_lock);
    for (;;) {
        With *entry = with_last;
        while (entry != NULL && entry->closing) {
            entry = entry->outer;
        }
        if (entry != NULL) {
            with_unlink(entry);
            pthread_mutex_unlock(&with_lock);
            with_run_close(entry);
            pthread_mutex_lock(&with_lock);
            continue;
        }
        // Closes that other threads are in the middle of.
        entry = with_last;
        while (entry != NULL && pthread_equal(entry->thread, pthread_self())) {
            entry = entry->outer;
        }
        if (entry == NULL || pthread_cond_timedwait(&with_changed, &with_lock, &limit) != 0) {
            break;
        }
    }
    pthread_mutex_unlock(&with_lock);
}

static void *with_leave(void *signalled) {
    (void)signalled;
    // This thread counts references while others may be counting them
    // without atomic steps: they stop doing so, and what they had begun is
    // done a moment later.
    destrier_sharing_forever();
    struct timespec moment = {0, 2000000};
    nanosleep(&moment, NULL);
    serial_thread = true;
    with_close_all();
    return NULL;
}

#ifdef DESTRIER_WINDOWS
static BOOL WINAPI with_console(DWORD event) {
    (void)event;
    static _Atomic bool once;
    if (!atomic_exchange(&once, true) && !atomic_load(&with_leaving)) {
        // Windows calls this on a small thread of its own.
        pthread_t thread;
        if (pthread_create(&thread, NULL, with_leave, NULL) == 0) {
            pthread_join(thread, NULL);
        }
        remove_temporaries();
    }
    return FALSE;  // and so the program ends
}

static void with_watch(void) {
    SetConsoleCtrlHandler(with_console, TRUE);
}
#else
static const int with_signals[] = {SIGINT, SIGTERM, SIGHUP};
#define WITH_SIGNALS (sizeof with_signals / sizeof with_signals[0])
static int with_pipe[2] = {-1, -1};

static void with_signal(int signal) {
    int problem = errno;
    // A second one ends the program at once.
    struct sigaction usual;
    memset(&usual, 0, sizeof usual);
    usual.sa_handler = SIG_DFL;
    for (size_t index = 0; index < WITH_SIGNALS; index++) {
        sigaction(with_signals[index], &usual, NULL);
    }
    unsigned char byte = (unsigned char)signal;
    ssize_t written = write(with_pipe[1], &byte, 1);
    (void)written;
    errno = problem;
}

static void *with_watch_main(void *argument) {
    (void)argument;
    sigset_t all;
    sigfillset(&all);
    sigdelset(&all, SIGSEGV);
    sigdelset(&all, SIGBUS);
    pthread_sigmask(SIG_BLOCK, &all, NULL);
    unsigned char signal = 0;
    while (read(with_pipe[0], &signal, 1) != 1) {
        if (errno != EINTR) {
            return NULL;
        }
    }
    prepare_thread_stack();
    with_leave(NULL);
    // Unless a thread is stuck writing: another may only be at it now.
    for (int tried = 0; tried < 100; tried++) {
        if (ftrylockfile(stdout) == 0) {
            fflush(stdout);
            funlockfile(stdout);
            break;
        }
        struct timespec moment = {0, 10000000};
        nanosleep(&moment, NULL);
    }
    remove_temporaries();
    kill(getpid(), signal);
    sleep(1);
    _exit(128 + signal);
}

// Called with the lock, by the first `with`. A signal the program ignores
// or handles already (a server, an app's window) is left alone.
static void with_watch(void) {
    if (pipe(with_pipe) != 0) {
        return;
    }
    fcntl(with_pipe[0], F_SETFD, FD_CLOEXEC);
    fcntl(with_pipe[1], F_SETFD, FD_CLOEXEC);
    pthread_attr_t attributes;
    pthread_attr_init(&attributes);
    pthread_attr_setdetachstate(&attributes, PTHREAD_CREATE_DETACHED);
    pthread_attr_setstacksize(&attributes, (size_t)8 * 1024 * 1024);
    pthread_t thread;
    int failed = pthread_create(&thread, &attributes, with_watch_main, NULL);
    pthread_attr_destroy(&attributes);
    if (failed != 0) {
        return;
    }
    for (size_t index = 0; index < WITH_SIGNALS; index++) {
        struct sigaction action;
        // Not its flags: macOS keeps SA_SIGINFO from the program that started
        // this one, when that one handled the signal.
        if (sigaction(with_signals[index], NULL, &action) == 0 &&
            action.sa_handler == SIG_DFL) {
            memset(&action, 0, sizeof action);
            action.sa_handler = with_signal;
            action.sa_flags = SA_RESTART;
            sigemptyset(&action.sa_mask);
            sigaction(with_signals[index], &action, NULL);
        }
    }
}
#endif

// A `with` opened a resource: `close` closes the value of `size` bytes at
// `value`, which the block holds until it is closed.
void *destrier_with_open(void (*close)(void *), const void *value, int64_t size) {
    With *entry = allocate_bytes(sizeof(With) + (size_t)size);
    entry->thread = pthread_self();
    entry->frame = (char *)__builtin_frame_address(0);
    entry->close = close;
    entry->closing = false;
    memcpy(entry->value, value, (size_t)size);
    pthread_mutex_lock(&with_lock);
    if (!with_watching) {
        with_watching = true;
        with_watch();
    }
    entry->outer = with_last;
    with_last = entry;
    pthread_mutex_unlock(&with_lock);
    return entry;
}

// The `with` is about to close the resource itself.
void destrier_with_closing(void *opened) {
    With *entry = opened;
    pthread_mutex_lock(&with_lock);
    bool taken = atomic_load(&with_leaving) && !with_leaver;
    if (!taken) {
        entry->closing = true;
        entry->limit = current_limit;
        current_limit = NULL;
    }
    pthread_mutex_unlock(&with_lock);
    if (taken) {
        with_wait_for_end();
    }
}

void destrier_with_closed(void *opened) {
    With *entry = opened;
    current_limit = entry->limit;
    pthread_mutex_lock(&with_lock);
    with_unlink(entry);
    pthread_cond_broadcast(&with_changed);
    pthread_mutex_unlock(&with_lock);
    free(entry);
}
#endif

static Staged *find_staged(Group *group, const char *normalized) {
    for (; group != NULL; group = group->parent) {
        for (Staged *staged = group->files; staged != NULL; staged = staged->next) {
            if (strcmp(staged->normalized, normalized) == 0) {
                return staged;
            }
        }
    }
    return NULL;
}

static void free_staged(Staged *staged) {
    free(staged->target);
    free(staged->normalized);
    free(staged->temporary);
    free(staged);
}

static void append_staged(Group *group, Staged *staged) {
    staged->next = NULL;
    Staged **slot = &group->files;
    while (*slot != NULL) {
        slot = &(*slot)->next;
    }
    *slot = staged;
}

static void hold_text(Group *group, const char *bytes, size_t length) {
    if (group->printed_length + length > group->printed_capacity) {
        size_t capacity = group->printed_capacity == 0 ? 256 : group->printed_capacity;
        while (capacity < group->printed_length + length) {
            capacity *= 2;
        }
        group->printed = realloc(group->printed, capacity);
        if (group->printed == NULL) {
            out_of_memory();
        }
        group->printed_capacity = capacity;
    }
    memcpy(group->printed + group->printed_length, bytes, length);
    group->printed_length += length;
}

// Holds a printed line: a byte for the stream ('o' for `print`, 'e' for
// `eprint`), its length, then the text and its line break, so that the
// group writes both streams in the order they were printed.
static void hold_line(Group *group, char stream, const String *string) {
    size_t length = (size_t)string->length + 1;
    hold_text(group, &stream, 1);
    hold_text(group, (const char *)&length, sizeof length);
    hold_text(group, string->bytes, (size_t)string->length);
    hold_text(group, "\n", 1);
}

// Writes out the lines `hold_line` held.
static void write_held(const char *held, size_t held_length) {
    size_t at = 0;
    while (at < held_length) {
        char stream = held[at];
        size_t length;
        memcpy(&length, held + at + 1, sizeof length);
        at += 1 + sizeof length;
        if (stream == 'e') {
            fflush(stdout);
            fwrite(held + at, 1, length, stderr);
        } else {
            fwrite(held + at, 1, length, stdout);
        }
        at += length;
    }
}

void destrier_atomic_begin(const String *writes) {
    if (current_group == NULL) {
        atomic_conflict = false;
    }
    Group *group = allocate_bytes(sizeof(Group));
    memset(group, 0, sizeof(Group));
    group->writes = writes;
    group->parent = current_group;
    current_group = group;
    if (group->parent == NULL) {
        store_group_begin(group);
    }
}

static void add_deleted_folder(Group *group, char *folder) {
    group->deleted_folders =
        realloc(group->deleted_folders, (group->deleted_folder_count + 1) * sizeof(char *));
    if (group->deleted_folders == NULL) {
        abort();
    }
    group->deleted_folders[group->deleted_folder_count++] = folder;
}

// Deletes a folder and everything inside it (links are removed, not
// followed); 0 on success, else errno is set.
static int remove_tree(const char *path) {
    struct stat information;
    if (lstat(path, &information) != 0) {
        return -1;
    }
    if (S_ISDIR(information.st_mode)) {
        DIR *folder = opendir(path);
        if (folder == NULL) {
            return -1;
        }
        struct dirent *entry;
        while ((entry = readdir(folder)) != NULL) {
            if (strcmp(entry->d_name, ".") == 0 || strcmp(entry->d_name, "..") == 0) {
                continue;
            }
            size_t length = strlen(path) + strlen(entry->d_name) + 2;
            char *inner = allocate_bytes(length);
            snprintf(inner, length, "%s/%s", path, entry->d_name);
            int result = remove_tree(inner);
            free(inner);
            if (result != 0) {
                int error = errno;
                closedir(folder);
                errno = error;
                return -1;
            }
        }
        closedir(folder);
        return rmdir(path);
    }
    return unlink(path);
}

static void add_folder(Group *group, char *folder) {
    group->folders = realloc(group->folders, (group->folder_count + 1) * sizeof(char *));
    if (group->folders == NULL) {
        out_of_memory();
    }
    group->folders[group->folder_count++] = folder;
}

static void atomic_put_in_place(Group *group);
void destrier_atomic_abort(void);

// Before a try again: a random pause, longer after each try (1 to 2, 4, 8,
// 16 ms), so that transactions that keep conflicting stop meeting.
static void atomic_pause(int64_t tries) {
    static _Thread_local unsigned int seed = 0;
    if (seed == 0) {
        seed = (unsigned int)time(NULL) ^ (unsigned int)(uintptr_t)&seed;
    }
    long most = 1000L << (tries < 4 ? tries : 4);
    struct timespec pause = {0, (most / 2 + rand_r(&seed) % most) * 1000L};
    nanosleep(&pause, NULL);
}

void destrier_atomic_commit(void) {
    Group *group = current_group;
    // The database commits first: a file put in place cannot be taken back.
    redis_group_prepare(group);
    sql_group_commit(group);
    atomic_put_in_place(group);
}

// Ends the group of an atomic block that finished, with a value
// (`succeeded`) or a failure. Gives 1 when the block must run again: its
// transaction conflicted with another, it is the thread's outermost group,
// and it has had fewer than ATOMIC_TRIES tries. The group is then undone.
int64_t destrier_atomic_end(int64_t succeeded, int64_t tries) {
    Group *group = current_group;
    bool outermost = group->parent == NULL;
    bool again_allowed = outermost && tries + 1 < ATOMIC_TRIES;
    if (!succeeded) {
        bool again = again_allowed && atomic_conflict;
        destrier_atomic_abort();
        if (again) {
            atomic_conflict = false;
            atomic_pause(tries);
            atomic_retrying = true;
        }
        return again;
    }
    // A request that arrived earlier needs a file this one claimed: it
    // gives way, before anything is committed.
    if (outermost && server_must_retry() && again_allowed) {
        destrier_atomic_abort();
        atomic_conflict = false;
        atomic_pause(tries);
        atomic_retrying = true;
        return 1;
    }
    // A write or a statement of the group met a conflict, and the group let
    // that failure go: what it did is not whole, so it runs again as well.
    if (outermost && atomic_conflict && again_allowed) {
        destrier_atomic_abort();
        atomic_conflict = false;
        atomic_pause(tries);
        atomic_retrying = true;
        return 1;
    }
    // Something the group read from a store changed since (or another
    // group runs alone): it runs again (see "Running alone").
    if (outermost && store_group_prepare(group)) {
        if (!again_allowed) {
            char message[128];
            snprintf(message, sizeof message,
                     "an atomic group's store writes conflicted with others %d times in a row",
                     ATOMIC_TRIES);
            raise_panic(copy_text(message));
        }
        destrier_atomic_abort();
        atomic_conflict = false;
        atomic_retrying = true;
        store_next_try = tries + 1 < STORE_TRIES ? STORES_AFTER : STORES_BY_ITSELF;
        return 1;
    }
    // A Redis key the group read changed since: it runs again. Redis has
    // no way to hold its writes until the database commits, so they go
    // first; once made they are not taken back.
    if (outermost && redis_group_prepare(group)) {
        // Other clients of the server are other programs, which nothing
        // here can make wait: a busy key gets more tries.
        if (tries + 1 >= REDIS_TRIES) {
            char message[128];
            snprintf(message, sizeof message,
                     "an atomic group's Redis keys were changed by others %d times in a row",
                     REDIS_TRIES);
            raise_panic(copy_text(message));
        }
        destrier_atomic_abort();
        atomic_conflict = false;
        atomic_pause(tries);
        atomic_retrying = true;
        return 1;
    }
    // A conflict at the commit: the transaction is rolled back already. Or
    // one the group let go on its last try: it must not pass for done.
    if ((sql_group_commit(group) || atomic_conflict) && outermost) {
        if (redis_group_applied()) {
            raise_panic(copy_text("an atomic group conflicted with another after its Redis "
                                  "writes were made"));
        }
        if (!again_allowed) {
            char message[128];
            snprintf(message, sizeof message,
                     "an atomic group conflicted with others %d times in a row",
                     ATOMIC_TRIES);
            raise_panic(copy_text(message));
        }
        destrier_atomic_abort();
        atomic_conflict = false;
        atomic_pause(tries);
        atomic_retrying = true;
        return 1;
    }
    atomic_put_in_place(group);
    return 0;
}

// Leaving a function early from inside `depth` atomic blocks: when the
// outermost of them is the thread's outermost group and its transaction
// conflicted, undoes them all and gives 1, so that it runs again.
int64_t destrier_atomic_retry(int64_t depth, int64_t tries) {
    Group *group = current_group;
    for (int64_t level = 1; level < depth && group != NULL; level++) {
        group = group->parent;
    }
    if (group == NULL || group->parent != NULL || !atomic_conflict ||
        tries + 1 >= ATOMIC_TRIES) {
        return 0;
    }
    for (int64_t level = 0; level < depth; level++) {
        destrier_atomic_abort();
    }
    atomic_conflict = false;
    atomic_pause(tries);
    atomic_retrying = true;
    return 1;
}

static void atomic_put_in_place(Group *group) {
    current_group = group->parent;
    if (group->parent == NULL) {
        atomic_retrying = false;
    }
    Group *parent = group->parent;
    Staged *staged = group->files;
    while (staged != NULL) {
        Staged *next = staged->next;
        if (parent != NULL) {
            Staged *existing = NULL;
            for (Staged *other = parent->files; other != NULL; other = other->next) {
                if (strcmp(other->normalized, staged->normalized) == 0) {
                    existing = other;
                }
            }
            if (existing != NULL) {
                if (staged->deleted) {
                    if (!existing->deleted) {
                        unlink(existing->temporary);
                        forget_temporary(existing->temporary);
                    }
                } else {
                    rename(staged->temporary, existing->temporary);
                    forget_temporary(staged->temporary);
                    if (existing->deleted) {
                        remember_temporary(existing->temporary);
                    }
                }
                existing->deleted = staged->deleted;
                free_staged(staged);
            } else {
                append_staged(parent, staged);
            }
        } else {
            if (staged->deleted) {
                if (unlink(staged->target) != 0 && errno != ENOENT) {
                    char message[512];
                    snprintf(message, sizeof message, "an atomic group could not delete %s: %s",
                             staged->target, strerror(errno));
                    raise_panic(copy_text(message));
                }
            } else if (rename(staged->temporary, staged->target) != 0) {
                char message[512];
                snprintf(message, sizeof message, "an atomic group could not put %s in place: %s",
                         staged->target, strerror(errno));
                raise_panic(copy_text(message));
            } else {
                forget_temporary(staged->temporary);
            }
            free_staged(staged);
        }
        staged = next;
    }
    for (size_t index = 0; index < group->folder_count; index++) {
        if (parent != NULL) {
            add_folder(parent, group->folders[index]);
        } else {
            free(group->folders[index]);
        }
    }
    free(group->folders);
    for (size_t index = 0; index < group->deleted_folder_count; index++) {
        if (parent != NULL) {
            add_deleted_folder(parent, group->deleted_folders[index]);
        } else {
            if (remove_tree(group->deleted_folders[index]) != 0 && errno != ENOENT) {
                char message[512];
                snprintf(message, sizeof message, "an atomic group could not delete %s: %s",
                         group->deleted_folders[index], strerror(errno));
                raise_panic(copy_text(message));
            }
            free(group->deleted_folders[index]);
        }
    }
    free(group->deleted_folders);
    if (parent != NULL) {
        hold_text(parent, group->printed, group->printed_length);
    } else if (group->printed_length > 0) {
        write_held(group->printed, group->printed_length);
    }
    log_pass_on(group);
    store_group_done(group, parent);
    server_group_done(group, parent, true);
    mail_group_done(group, parent, true);
    metric_group_done(group, parent, true);
    redis_group_done(group, parent, true);
    if (parent == NULL) {
        server_turn_done();
    }
    free(group->printed);
    free(group);
}

void destrier_atomic_abort(void) {
    Group *group = current_group;
    if (group->parent == NULL) {
        atomic_retrying = false;
    }
    sql_group_abort(group);
    store_group_abort(group);
    current_group = group->parent;
    server_group_done(group, group->parent, false);
    mail_group_done(group, group->parent, false);
    metric_group_done(group, group->parent, false);
    redis_group_done(group, group->parent, false);
    if (group->parent == NULL) {
        server_turn_done();
    }
    log_drop(group);
    Staged *staged = group->files;
    while (staged != NULL) {
        Staged *next = staged->next;
        if (!staged->deleted) {
            unlink(staged->temporary);
            forget_temporary(staged->temporary);
        }
        free_staged(staged);
        staged = next;
    }
    // Newest first, so that a folder created inside another goes first.
    for (size_t index = group->folder_count; index > 0; index--) {
        rmdir(group->folders[index - 1]);
        free(group->folders[index - 1]);
    }
    free(group->folders);
    for (size_t index = 0; index < group->deleted_folder_count; index++) {
        free(group->deleted_folders[index]);
    }
    free(group->deleted_folders);
    free(group->printed);
    free(group);
}

// Whether code runs inside an atomic group, where blocks stay on one thread.
static bool in_atomic_group(void) {
    return current_group != NULL;
}

void destrier_print(String *string) {
    if (current_group != NULL) {
        hold_line(current_group, 'o', string);
        return;
    }
    fwrite(string->bytes, 1, (size_t)string->length, stdout);
    fputc('\n', stdout);
}

// `eprint`: a line on the error output. What `print` wrote before it is
// written out first, so that a terminal shows both in the written order.
void destrier_eprint(String *string) {
    if (current_group != NULL) {
        hold_line(current_group, 'e', string);
        return;
    }
    fflush(stdout);
    fwrite(string->bytes, 1, (size_t)string->length, stderr);
    fputc('\n', stderr);
}

// `write_output`: text or bytes as they are, sent on at once, for what reads
// them at the other end.
void destrier_output_bytes(String *bytes) {
    if (current_group != NULL) {
        size_t length = (size_t)bytes->length;
        hold_text(current_group, "o", 1);
        hold_text(current_group, (const char *)&length, sizeof length);
        hold_text(current_group, bytes->bytes, length);
        return;
    }
    fwrite(bytes->bytes, 1, (size_t)bytes->length, stdout);
    fflush(stdout);
}

// ----- Logging -------------------------------------------------------------
//
// The `log` module's lines, and the server's line per request. A line goes
// to standard output (beside what `print` writes, in order with it),
// standard error or the end of a file. Inside an atomic group it is held
// like printed text: written when the outermost group commits, dropped
// when it fails.

enum { LOG_DEBUG, LOG_INFO, LOG_WARNING, LOG_ERROR };
enum { LOG_STANDARD, LOG_ERROR_OUTPUT, LOG_FILE };

static const char *const log_level_names[] = {"debug", "info", "warning", "error"};

static pthread_mutex_t log_lock = PTHREAD_MUTEX_INITIALIZER;

// Writes a finished line (with its line break) now.
static void log_put(const char *path, const char *text, size_t length) {
    pthread_mutex_lock(&log_lock);
    if (path == NULL) {
        fflush(stdout);
        fwrite(text, 1, length, stderr);
        fflush(stderr);
    } else {
        FILE *file = fopen(path, "a");
        if (file == NULL) {
            fprintf(stderr, "log: cannot write to %s: %s\n", path, strerror(errno));
            fwrite(text, 1, length, stderr);
        } else {
            fwrite(text, 1, length, file);
            fclose(file);
        }
    }
    pthread_mutex_unlock(&log_lock);
}

static void log_pass_on(Group *group) {
    HeldLog *held = group->logs;
    group->logs = NULL;
    if (group->parent != NULL) {
        HeldLog **slot = &group->parent->logs;
        while (*slot != NULL) {
            slot = &(*slot)->next;
        }
        *slot = held;
        return;
    }
    if (held == NULL) {
        // Nothing to write after what was printed: `fflush` would only
        // take `stdout`'s lock, which every thread's groups would wait on.
        return;
    }
    fflush(stdout);
    while (held != NULL) {
        HeldLog *next = held->next;
        log_put(held->path, held->text, held->length);
        free(held->path);
        free(held->text);
        free(held);
        held = next;
    }
}

static void log_drop(Group *group) {
    HeldLog *held = group->logs;
    group->logs = NULL;
    while (held != NULL) {
        HeldLog *next = held->next;
        free(held->path);
        free(held->text);
        free(held);
        held = next;
    }
}

// Growing text for one line: on the stack until it outgrows `room`.
typedef struct LogText {
    char *bytes;
    size_t length;
    size_t capacity;
    char room[512];
} LogText;

static void log_text_start(LogText *text) {
    text->bytes = text->room;
    text->length = 0;
    text->capacity = sizeof text->room;
    text->room[0] = '\0';
}

static void log_text_end(LogText *text) {
    if (text->bytes != text->room) {
        free(text->bytes);
    }
}

// The text in memory of its own, for a caller that keeps it.
static char *log_text_take(LogText *text) {
    if (text->bytes != text->room) {
        char *bytes = text->bytes;
        text->bytes = text->room;
        return bytes;
    }
    char *bytes = allocate_bytes(text->length + 1);
    memcpy(bytes, text->room, text->length + 1);
    return bytes;
}

static void log_add(LogText *text, const char *bytes, size_t length) {
    if (text->length + length + 1 > text->capacity) {
        size_t capacity = text->capacity * 2;
        while (capacity < text->length + length + 1) {
            capacity *= 2;
        }
        if (text->bytes == text->room) {
            char *grown = malloc(capacity);
            if (grown == NULL) {
                out_of_memory();
            }
            memcpy(grown, text->room, text->length);
            text->bytes = grown;
        } else {
            text->bytes = realloc(text->bytes, capacity);
            if (text->bytes == NULL) {
                out_of_memory();
            }
        }
        text->capacity = capacity;
    }
    memcpy(text->bytes + text->length, bytes, length);
    text->length += length;
    text->bytes[text->length] = '\0';
}

static void log_add_text(LogText *text, const char *bytes) {
    log_add(text, bytes, strlen(bytes));
}

// A JSON string, quotes included. Runs of characters that need no escape
// are added at once.
static void log_add_json(LogText *text, const char *bytes) {
    log_add(text, "\"", 1);
    const unsigned char *run = (const unsigned char *)bytes;
    const unsigned char *at = run;
    for (; *at != '\0'; at++) {
        if (*at >= 0x20 && *at != '"' && *at != '\\') {
            continue;
        }
        log_add(text, (const char *)run, (size_t)(at - run));
        run = at + 1;
        switch (*at) {
        case '"':
            log_add(text, "\\\"", 2);
            break;
        case '\\':
            log_add(text, "\\\\", 2);
            break;
        case '\n':
            log_add(text, "\\n", 2);
            break;
        case '\r':
            log_add(text, "\\r", 2);
            break;
        case '\t':
            log_add(text, "\\t", 2);
            break;
        default: {
            char escaped[8];
            snprintf(escaped, sizeof escaped, "\\u%04x", *at);
            log_add_text(text, escaped);
        }
        }
    }
    log_add(text, (const char *)run, (size_t)(at - run));
    log_add(text, "\"", 1);
}

// A value in a text line: as it is when it is one plain word, else quoted
// like a JSON string.
static void log_add_value(LogText *text, const char *value) {
    bool plain = value[0] != '\0';
    const unsigned char *at = (const unsigned char *)value;
    for (; *at != '\0'; at++) {
        if (*at <= ' ' || *at == '"' || *at == '=' || *at == '\\' || *at == 0x7f) {
            plain = false;
            break;
        }
    }
    if (plain) {
        log_add(text, value, (size_t)(at - (const unsigned char *)value));
    } else {
        log_add_json(text, value);
    }
}

// A message in a text line: one line, with line breaks written `\n`.
static void log_add_message(LogText *text, const char *message) {
    const char *run = message;
    const char *at = message;
    for (; *at != '\0'; at++) {
        if (*at != '\n' && *at != '\r') {
            continue;
        }
        log_add(text, run, (size_t)(at - run));
        log_add(text, *at == '\n' ? "\\n" : "\\r", 2);
        run = at + 1;
    }
    log_add(text, run, (size_t)(at - run));
}

// Two digits of `value` at `out`.
static void log_two_digits(char *out, int value) {
    out[0] = (char)('0' + value / 10);
    out[1] = (char)('0' + value % 10);
}

// The time now, as 2026-12-17T10:30:00.123Z. The date and second are
// written once per second and thread; most lines only add milliseconds.
static void log_add_time(LogText *text) {
    static _Thread_local time_t written_second = -1;
    static _Thread_local char written[32];
    struct timespec moment;
    clock_gettime(CLOCK_REALTIME, &moment);
    if (moment.tv_sec != written_second) {
        struct tm parts;
        time_t seconds = moment.tv_sec;
        gmtime_r(&seconds, &parts);
        snprintf(written, sizeof written, "%04d-%02d-%02dT%02d:%02d:%02d.", parts.tm_year + 1900,
                 parts.tm_mon + 1, parts.tm_mday, parts.tm_hour, parts.tm_min, parts.tm_sec);
        written_second = moment.tv_sec;
    }
    size_t length = strlen(written);
    char line[40];
    memcpy(line, written, length);
    int milliseconds = (int)(moment.tv_nsec / 1000000);
    line[length] = (char)('0' + milliseconds / 100);
    log_two_digits(line + length + 1, milliseconds % 100);
    line[length + 3] = 'Z';
    log_add(text, line, length + 4);
}

// One field of a line. `number` marks a value written as a JSON number.
typedef struct LogField {
    const char *name;
    const char *value;
    bool number;
} LogField;

// Whether standard output (0) and standard error (1) are terminals, and
// whether NO_COLOR is set: asked once, not for every line.
static int log_terminals[2] = {-1, -1};
static int log_no_color = -1;

static bool log_terminal(int output) {
    if (output == LOG_FILE) {
        return false;
    }
    int slot = output == LOG_STANDARD ? 0 : 1;
    int known = __atomic_load_n(&log_terminals[slot], __ATOMIC_RELAXED);
    if (known < 0) {
        known = isatty(slot == 0 ? STDOUT_FILENO : STDERR_FILENO) ? 1 : 0;
        __atomic_store_n(&log_terminals[slot], known, __ATOMIC_RELAXED);
    }
    return known == 1;
}

static bool log_colors_off(void) {
    int known = __atomic_load_n(&log_no_color, __ATOMIC_RELAXED);
    if (known < 0) {
        known = getenv("NO_COLOR") != NULL ? 1 : 0;
        __atomic_store_n(&log_no_color, known, __ATOMIC_RELAXED);
    }
    return known == 1;
}

#include <limits.h>
#ifdef __GLIBC__
#include <stdio_ext.h>
#endif
#ifndef PIPE_BUF
#define PIPE_BUF 512
#endif

// Writes a whole line to a file descriptor. A line that fits in one
// atomic pipe write needs no lock: lines from several threads never mix.
static void log_write_line(int descriptor, const char *text, size_t length) {
    bool locked = length > PIPE_BUF;
    if (locked) {
        pthread_mutex_lock(&log_lock);
    }
    while (length > 0) {
        ssize_t written = write(descriptor, text, length);
        if (written < 0 && errno == EINTR) {
            continue;
        }
        if (written <= 0) {
            break;
        }
        text += written;
        length -= (size_t)written;
    }
    if (locked) {
        pthread_mutex_unlock(&log_lock);
    }
}

// Writes (or holds) one line. `format` is "text", "json" or "" (text when
// the output is a terminal, JSON otherwise).
static void log_line(int output, const char *path, const char *format, int level,
                     const char *logger, const char *message, const LogField *fields,
                     size_t field_count) {
    bool terminal = log_terminal(output);
    bool json = (format[0] == 'j' && strcmp(format, "json") == 0) ||
                (strcmp(format, "text") != 0 && !terminal);
    // Colors only on a terminal, and not when NO_COLOR is set.
    bool color = terminal && !log_colors_off();
    char trace[33] = "";
#ifdef DESTRIER_OBSERVE
    if (trace_on && trace_current != NULL) {
        for (int index = 0; index < 16; index++) {
            snprintf(trace + index * 2, 3, "%02x", trace_current->trace[index]);
        }
    }
#endif
    LogText text;
    log_text_start(&text);
    if (json) {
        log_add(&text, "{\"time\":\"", 9);
        log_add_time(&text);
        log_add(&text, "\",\"level\":\"", 11);
        log_add_text(&text, log_level_names[level]);
        log_add(&text, "\"", 1);
        if (logger[0] != '\0') {
            log_add(&text, ",\"logger\":", 10);
            log_add_json(&text, logger);
        }
        log_add(&text, ",\"message\":", 11);
        log_add_json(&text, message);
        for (size_t index = 0; index < field_count; index++) {
            log_add(&text, ",", 1);
            log_add_json(&text, fields[index].name);
            log_add(&text, ":", 1);
            if (fields[index].number) {
                log_add_text(&text, fields[index].value);
            } else {
                log_add_json(&text, fields[index].value);
            }
        }
        if (trace[0] != '\0') {
            log_add_text(&text, ",\"trace_id\":\"");
            log_add_text(&text, trace);
            log_add(&text, "\"", 1);
        }
        log_add(&text, "}\n", 2);
    } else {
        static const char *const colors[] = {"\033[2m", "\033[32m", "\033[33m", "\033[31m"};
        static const char *const labels[] = {"DEBUG  ", "INFO   ", "WARNING", "ERROR  "};
        if (color) {
            log_add_text(&text, "\033[2m");
        }
        log_add_time(&text);
        log_add_text(&text, color ? "\033[0m " : " ");
        if (color) {
            log_add_text(&text, colors[level]);
        }
        log_add_text(&text, labels[level]);
        log_add_text(&text, color ? "\033[0m " : " ");
        if (logger[0] != '\0') {
            if (color) {
                log_add_text(&text, "\033[1m");
            }
            log_add_text(&text, logger);
            log_add_text(&text, color ? ":\033[0m " : ": ");
        }
        log_add_message(&text, message);
        for (size_t index = 0; index < field_count; index++) {
            log_add(&text, " ", 1);
            if (color) {
                log_add_text(&text, "\033[2m");
            }
            log_add_text(&text, fields[index].name);
            log_add_text(&text, color ? "=\033[0m" : "=");
            log_add_value(&text, fields[index].value);
        }
        if (trace[0] != '\0') {
            log_add_text(&text, color ? " \033[2mtrace_id=\033[0m" : " trace_id=");
            log_add_text(&text, trace);
        }
        log_add(&text, "\n", 1);
    }
    if (current_group != NULL) {
        if (output != LOG_FILE) {
            // Held with what `print` and `eprint` wrote, in their order.
            char stream = output == LOG_STANDARD ? 'o' : 'e';
            hold_text(current_group, &stream, 1);
            hold_text(current_group, (const char *)&text.length, sizeof text.length);
            hold_text(current_group, text.bytes, text.length);
            log_text_end(&text);
            return;
        }
        HeldLog *held = allocate_bytes(sizeof(HeldLog));
        held->path = copy_text(path);
        held->length = text.length;
        held->text = log_text_take(&text);
        held->next = NULL;
        HeldLog **slot = &current_group->logs;
        while (*slot != NULL) {
            slot = &(*slot)->next;
        }
        *slot = held;
        return;
    }
    if (output == LOG_FILE) {
        log_put(path, text.bytes, text.length);
    } else {
        // After what was printed before it, in one `write`. `fflush` only
        // when something waits: it takes the lock on `stdout`.
#ifdef __GLIBC__
        if (__fpending(stdout) != 0)
#endif
        {
            fflush(stdout);
        }
        log_write_line(output == LOG_STANDARD ? STDOUT_FILENO : STDERR_FILENO, text.bytes,
                       text.length);
    }
    log_text_end(&text);
}

static int log_level_of(const char *name) {
    for (int level = LOG_DEBUG; level <= LOG_ERROR; level++) {
        if (strcmp(name, log_level_names[level]) == 0) {
            return level;
        }
    }
    return LOG_INFO;
}

static int log_output_of(const char *name) {
    return strcmp(name, "error") == 0  ? LOG_ERROR_OUTPUT
           : strcmp(name, "file") == 0 ? LOG_FILE
                                       : LOG_STANDARD;
}

// Fields as the library writes them: each its length in characters, `:`,
// then the text. Gives how many were read into `fields` (each malloc'd).
static size_t log_fields(const char *bytes, size_t length, char **fields, size_t room) {
    size_t count = 0;
    const char *at = bytes;
    const char *end = bytes + length;
    while (at < end && count < room) {
        char *colon;
        unsigned long long characters = strtoull(at, &colon, 10);
        if (colon >= end || *colon != ':') {
            break;
        }
        const char *start = colon + 1;
        const char *stop = start;
        while (characters > 0 && stop < end) {
            stop++;
            while (stop < end && ((unsigned char)*stop & 0xC0) == 0x80) {
                stop++;
            }
            characters--;
        }
        fields[count] = strndup(start, (size_t)(stop - start));
        count++;
        at = stop;
    }
    return count;
}

// The server's logger (`Server(logger = ...)`), set by `log_run("server",
// ...)` before it serves; `log_server_on` is false with `logger = none`.
static bool log_server_on = false;
static int log_server_output = LOG_STANDARD;
static char *log_server_path = NULL;
static char *log_server_format = NULL;
static int log_server_level = LOG_INFO;
static char *log_server_name = NULL;
static LogField *log_server_fields = NULL;
static size_t log_server_field_count = 0;

#define LOG_FIELD_ROOM 512

#ifdef DESTRIER_OBSERVE
static void report_logged(const char *logger, const char *message, const LogField *fields,
                          size_t count);
#endif

// What the `log` module calls. "write": output, path, format, level,
// logger's name, message, then names and values in turns. "server": the
// same before the message (none for `logger = none`), the server's
// logger kept for its request lines. Gives "".
String *destrier_log_run(String *operation, String *arguments) {
    char *fields[LOG_FIELD_ROOM] = {0};
    size_t count =
        log_fields(arguments->bytes, (size_t)arguments->length, fields, LOG_FIELD_ROOM);
    bool server = strcmp(operation->bytes, "server") == 0;
    size_t fixed = server ? 5 : 6;
    if (server && count < fixed) {
        log_server_on = false;
    } else if (count >= fixed) {
        size_t pairs = (count - fixed) / 2;
        LogField *named = allocate_bytes((pairs + 1) * sizeof(LogField));
        for (size_t index = 0; index < pairs; index++) {
            named[index].name = fields[fixed + index * 2];
            named[index].value = fields[fixed + index * 2 + 1];
            named[index].number = false;
        }
        int output = log_output_of(fields[0]);
        int level = log_level_of(fields[3]);
        if (server) {
            pthread_mutex_lock(&log_lock);
            log_server_on = true;
            log_server_output = output;
            free(log_server_path);
            log_server_path = copy_text(fields[1]);
            free(log_server_format);
            log_server_format = copy_text(fields[2]);
            log_server_level = level;
            free(log_server_name);
            log_server_name = copy_text(fields[4]);
            // The old fields' text is kept: a server is set up once.
            log_server_fields = named;
            log_server_field_count = pairs;
            pthread_mutex_unlock(&log_lock);
            // Their text now belongs to the server's logger.
            for (size_t index = 0; index < fixed; index++) {
                free(fields[index]);
            }
            for (size_t index = fixed + pairs * 2; index < count; index++) {
                free(fields[index]);
            }
            return destrier_string_new("", 0);
        }
        log_line(output, fields[1], fields[2], level, fields[4], fields[5], named, pairs);
#ifdef DESTRIER_OBSERVE
        if (level == LOG_ERROR) {
            report_logged(fields[4], fields[5], named, pairs);
        }
#endif
        free(named);
    }
    for (size_t index = 0; index < count; index++) {
        free(fields[index]);
    }
    return destrier_string_new("", 0);
}

// A line of the server's logger, after its own fields.
static void log_server_line(int level, const char *message, const LogField *extra,
                            size_t extra_count) {
    if (!log_server_on || level < log_server_level) {
        return;
    }
    size_t total = log_server_field_count + extra_count;
    LogField room[16];
    LogField *all = total <= 16 ? room : allocate_bytes((total + 1) * sizeof(LogField));
    memcpy(all, log_server_fields, log_server_field_count * sizeof(LogField));
    memcpy(all + log_server_field_count, extra, extra_count * sizeof(LogField));
    // Request lines are written by the server's own threads, outside any
    // handler's group.
    Group *group = current_group;
    current_group = NULL;
    log_line(log_server_output, log_server_path, log_server_format, level, log_server_name,
             message, all, total);
    current_group = group;
    if (all != room) {
        free(all);
    }
}

int64_t destrier_int_clamp(int64_t word);

// `read_input`: the next `count` bytes of the standard input, waiting for
// them to come; fewer only at its end. What `read_line` left is read first.
String *destrier_input_bytes(int64_t word) {
    fflush(stdout);
    int64_t count = destrier_int_clamp(word);
    size_t wanted = count > 0 ? (size_t)count : 0;
    // Grown as bytes come: the count may be a mistake of who writes it.
    size_t capacity = wanted < 65536 ? wanted + 1 : 65536;
    size_t length = 0;
    char *buffer = allocate_bytes(capacity);
    while (length < wanted) {
        if (length == capacity) {
            capacity *= 2;
            buffer = realloc(buffer, capacity);
            if (buffer == NULL) {
                out_of_memory();
            }
        }
        size_t room = capacity - length;
        size_t part = fread(buffer + length, 1, room < wanted - length ? room : wanted - length,
                            stdin);
        if (part == 0) {
            break;
        }
        length += part;
    }
    String *bytes = destrier_string_new(buffer, (int64_t)length);
    free(buffer);
    return bytes;
}

// A line without its line break, or NULL at the end of input.
String *destrier_read_line(void) {
    fflush(stdout);
    size_t capacity = 128;
    size_t length = 0;
    char *buffer = allocate_bytes(capacity);
    int character;
    bool any = false;
    while ((character = fgetc(stdin)) != EOF) {
        any = true;
        if (character == '\n') {
            break;
        }
        if (length + 1 >= capacity) {
            capacity *= 2;
            buffer = realloc(buffer, capacity);
            if (buffer == NULL) {
                out_of_memory();
            }
        }
        buffer[length++] = (char)character;
    }
    if (!any) {
        free(buffer);
        return NULL;
    }
    if (length > 0 && buffer[length - 1] == '\r') {
        length--;
    }
    String *line = destrier_string_new(buffer, (int64_t)length);
    free(buffer);
    return line;
}

// The file's contents, or NULL with `*error` set to a message.
// The whole file, as it is; NULL with `*error` set when it cannot be read.
String *destrier_read_bytes(String *path, String **error) {
    // Inside an atomic group, a file the group wrote reads as written.
    const char *opened = path->bytes;
    if (current_group != NULL) {
        char *normalized = normalized_path(path->bytes);
        Staged *staged = find_staged(current_group, normalized);
        free(normalized);
        if (staged != NULL && staged->deleted) {
            *error = string_from_c(strerror(ENOENT));
            return NULL;
        }
        if (staged != NULL) {
            opened = staged->temporary;
        }
    }
    FILE *file = fopen(opened, "rb");
    if (file == NULL) {
        *error = string_from_c(strerror(errno));
        return NULL;
    }
    size_t capacity = 4096;
    size_t length = 0;
    char *buffer = allocate_bytes(capacity);
    size_t read;
    while ((read = fread(buffer + length, 1, capacity - length, file)) > 0) {
        length += read;
        if (length == capacity) {
            capacity *= 2;
            buffer = realloc(buffer, capacity);
            if (buffer == NULL) {
                out_of_memory();
            }
        }
    }
    bool failed = ferror(file) != 0;
    int saved = errno;
    fclose(file);
    if (failed) {
        free(buffer);
        *error = string_from_c(strerror(saved));
        return NULL;
    }
    String *contents = destrier_string_new(buffer, (int64_t)length);
    free(buffer);
    return contents;
}

int64_t destrier_bytes_text_error(String *bytes);

// The whole file, as text: fails when it is not UTF-8.
String *destrier_read_file(String *path, String **error) {
    String *contents = destrier_read_bytes(path, error);
    if (contents == NULL) {
        return NULL;
    }
    int64_t position = destrier_bytes_text_error(contents);
    if (position >= 0) {
        destrier_release(contents);
        char message[96];
        snprintf(message, sizeof message,
                 "not UTF-8 text at byte %lld (read it with read_bytes)", (long long)position);
        *error = string_from_c(message);
        return NULL;
    }
    return contents;
}

// NULL on success, or an error message.
String *destrier_write_file(String *path, String *contents) {
    Staged *staged = NULL;
    const char *opened = path->bytes;
    if (current_group != NULL) {
        // Written next to the target, so that putting it in place is a
        // rename, and so that a directory that does not exist fails now.
        char *normalized = normalized_path(path->bytes);
        for (Staged *other = current_group->files; other != NULL; other = other->next) {
            if (strcmp(other->normalized, normalized) == 0) {
                staged = other;
            }
        }
        if (staged == NULL && find_staged(current_group, normalized) == NULL &&
            !server_claim(normalized)) {
            free(normalized);
            return string_from_c(CLAIM_CONFLICT);
        }
        if (staged != NULL) {
            free(normalized);
        } else {
            staged = allocate_bytes(sizeof(Staged));
            staged->target = copy_text(path->bytes);
            staged->normalized = normalized;
            size_t length = strlen(path->bytes) + 64;
            staged->temporary = allocate_bytes(length);
            snprintf(staged->temporary, length, "%s.destrier-%ld-%" PRId64, path->bytes,
                     (long)getpid(), atomic_fetch_add(&temporary_counter, 1));
            staged->deleted = false;
            staged->next = NULL;
        }
        opened = staged->temporary;
    }
    FILE *file = fopen(opened, "wb");
    if (file == NULL) {
        int saved = errno;
        if (staged != NULL && find_staged(current_group, staged->normalized) != staged) {
            free_staged(staged);
        }
        return string_from_c(strerror(saved));
    }
    if (staged != NULL && find_staged(current_group, staged->normalized) != staged) {
        remember_temporary(staged->temporary);
        append_staged(current_group, staged);
    } else if (staged != NULL && staged->deleted) {
        staged->deleted = false;
        remember_temporary(staged->temporary);
    }
    size_t written = fwrite(contents->bytes, 1, (size_t)contents->length, file);
    int saved = errno;
    if (fclose(file) != 0 || written != (size_t)contents->length) {
        return string_from_c(strerror(saved != 0 ? saved : errno));
    }
    return NULL;
}

// The staged entry of a path in the innermost group that has one, or NULL.
static Staged *staged_file(const char *path) {
    if (current_group == NULL) {
        return NULL;
    }
    char *normalized = normalized_path(path);
    Staged *staged = find_staged(current_group, normalized);
    free(normalized);
    return staged;
}

// Whether a file (or folder) exists, as the current group sees it.
bool destrier_file_exists(String *path) {
    Staged *staged = staged_file(path->bytes);
    if (staged != NULL) {
        return !staged->deleted;
    }
    struct stat information;
    return stat(path->bytes, &information) == 0;
}

// NULL on success, or an error message. Creates the file when missing.
String *destrier_append_file(String *path, String *contents) {
    if (current_group == NULL) {
        FILE *file = fopen(path->bytes, "ab");
        if (file == NULL) {
            return string_from_c(strerror(errno));
        }
        size_t written = fwrite(contents->bytes, 1, (size_t)contents->length, file);
        int saved = errno;
        if (fclose(file) != 0 || written != (size_t)contents->length) {
            return string_from_c(strerror(saved != 0 ? saved : errno));
        }
        return NULL;
    }
    // Inside a group: the file as the group sees it, plus the new text,
    // written to the group's temporary file. Claimed first, so that what it
    // reads is not about to change.
    char *claimed = normalized_path(path->bytes);
    bool allowed = find_staged(current_group, claimed) != NULL || server_claim(claimed);
    free(claimed);
    if (!allowed) {
        return string_from_c(CLAIM_CONFLICT);
    }
    String *error = NULL;
    String *old = destrier_read_bytes(path, &error);
    if (old == NULL) {
        bool missing = error->length == (int64_t)strlen(strerror(ENOENT)) &&
                       memcmp(error->bytes, strerror(ENOENT), (size_t)error->length) == 0;
        if (!missing) {
            return error;
        }
        destrier_release(error);
        old = destrier_string_new("", 0);
    }
    char *bytes = allocate_bytes((size_t)(old->length + contents->length) + 1);
    memcpy(bytes, old->bytes, (size_t)old->length);
    memcpy(bytes + old->length, contents->bytes, (size_t)contents->length);
    String *joined = destrier_string_new(bytes, old->length + contents->length);
    free(bytes);
    destrier_release(old);
    String *message = destrier_write_file(path, joined);
    destrier_release(joined);
    return message;
}

// NULL on success, or an error message.
String *destrier_delete_file(String *path) {
    if (current_group == NULL) {
        if (unlink(path->bytes) != 0) {
            // macOS answers EPERM for a folder, Linux EISDIR: the same
            // message everywhere.
            int error = errno;
            struct stat seen;
            if (error == EPERM && stat(path->bytes, &seen) == 0 && S_ISDIR(seen.st_mode)) {
                error = EISDIR;
            }
            return string_from_c(strerror(error));
        }
        return NULL;
    }
    char *normalized = normalized_path(path->bytes);
    Staged *seen = find_staged(current_group, normalized);
    if (seen == NULL && !server_claim(normalized)) {
        free(normalized);
        return string_from_c(CLAIM_CONFLICT);
    }
    struct stat information;
    if (seen != NULL ? seen->deleted : stat(path->bytes, &information) != 0) {
        int error = seen != NULL ? ENOENT : errno;
        free(normalized);
        return string_from_c(strerror(error));
    }
    if (seen == NULL && S_ISDIR(information.st_mode)) {
        // As `unlink` outside a group: only files are deleted.
        free(normalized);
        return string_from_c(strerror(EISDIR));
    }
    Staged *own = NULL;
    for (Staged *staged = current_group->files; staged != NULL; staged = staged->next) {
        if (strcmp(staged->normalized, normalized) == 0) {
            own = staged;
        }
    }
    if (own != NULL) {
        free(normalized);
        unlink(own->temporary);
        forget_temporary(own->temporary);
        own->deleted = true;
        return NULL;
    }
    // Not written by this group: stage the deletion here.
    Staged *deletion = allocate_bytes(sizeof(Staged));
    deletion->target = copy_text(path->bytes);
    deletion->normalized = normalized;
    size_t length = strlen(path->bytes) + 64;
    deletion->temporary = allocate_bytes(length);
    snprintf(deletion->temporary, length, "%s.destrier-%ld-%" PRId64, path->bytes,
             (long)getpid(), atomic_fetch_add(&temporary_counter, 1));
    deletion->deleted = true;
    append_staged(current_group, deletion);
    return NULL;
}

// What `file_info` tells: "size nanoseconds f" (or "d" for a folder), the
// nanoseconds since 1970 of the last change; NULL with `*error` set when
// there is no such file.
String *destrier_file_facts(String *path, String **error) {
    const char *opened = path->bytes;
    Staged *staged = staged_file(path->bytes);
    if (staged != NULL && staged->deleted) {
        *error = string_from_c(strerror(ENOENT));
        return NULL;
    }
    if (staged != NULL) {
        opened = staged->temporary;
    }
    struct stat information;
    if (stat(opened, &information) != 0) {
        *error = string_from_c(strerror(errno));
        return NULL;
    }
    bool folder = S_ISDIR(information.st_mode);
#if defined(__APPLE__)
    int64_t fraction = information.st_mtimespec.tv_nsec;
#elif defined(DESTRIER_WINDOWS)
    int64_t fraction = 0;
#else
    int64_t fraction = information.st_mtim.tv_nsec;
#endif
    char text[96];
    // As `ls` shows them: `rwxr-xr-x`.
    char permissions[10] = "---------";
    for (int bit = 0; bit < 9; bit++) {
        if (information.st_mode & (0400 >> bit)) {
            permissions[bit] = "rwx"[bit % 3];
        }
    }
    snprintf(text, sizeof text, "%lld %lld %c %s", folder ? 0LL : (long long)information.st_size,
             (long long)information.st_mtime * 1000000000LL + (long long)fraction,
             folder ? 'd' : 'f', permissions);
    return string_from_c(text);
}

// `set_permissions`: NULL on success, or an error message. In an atomic
// group the change is kept with the file's new contents, put in place when
// the group ends; a folder's is made at once.
String *destrier_file_mode(String *path, int64_t word) {
    mode_t mode = (mode_t)(destrier_int_clamp(word) & 0777);
    const char *changed = path->bytes;
    struct stat information;
    if (current_group != NULL) {
        Staged *staged = staged_file(path->bytes);
        if (staged == NULL && stat(path->bytes, &information) == 0 &&
            !S_ISDIR(information.st_mode)) {
            String *error = NULL;
            String *contents = destrier_read_bytes(path, &error);
            if (contents == NULL) {
                return error;
            }
            error = destrier_write_file(path, contents);
            destrier_release(contents);
            if (error != NULL) {
                return error;
            }
            staged = staged_file(path->bytes);
        }
        if (staged != NULL && staged->deleted) {
            return string_from_c(strerror(ENOENT));
        }
        if (staged != NULL) {
            changed = staged->temporary;
        }
    }
#ifdef DESTRIER_WEB
    (void)mode;
    return string_from_c(stat(changed, &information) != 0 ? strerror(errno) : strerror(ENOSYS));
#else
    return chmod(changed, mode) == 0 ? NULL : string_from_c(strerror(errno));
#endif
}

// At most `count` bytes of a file from byte `start` on, fewer at its end;
// NULL with `*error` set when it cannot be read.

String *destrier_file_part(String *path, int64_t start, int64_t count, String **error) {
    int64_t from = destrier_int_clamp(start);
    int64_t most = destrier_int_clamp(count);
    const char *opened = path->bytes;
    Staged *staged = staged_file(path->bytes);
    if (staged != NULL && staged->deleted) {
        *error = string_from_c(strerror(ENOENT));
        return NULL;
    }
    if (staged != NULL) {
        opened = staged->temporary;
    }
    FILE *file = fopen(opened, "rb");
    if (file == NULL) {
        *error = string_from_c(strerror(errno));
        return NULL;
    }
    setvbuf(file, NULL, _IONBF, 0);
#ifdef DESTRIER_WINDOWS
    int moved = _fseeki64(file, from, SEEK_SET);
#else
    int moved = fseeko(file, (off_t)from, SEEK_SET);
#endif
    char *bytes = allocate_bytes((size_t)most + 1);
    size_t length = moved == 0 ? fread(bytes, 1, (size_t)most, file) : 0;
    bool failed = moved != 0 || ferror(file) != 0;
    int saved = errno;
    fclose(file);
    String *part = NULL;
    if (failed) {
        *error = string_from_c(strerror(saved));
    } else {
        part = destrier_string_new(bytes, (int64_t)length);
    }
    free(bytes);
    return part;
}

// Whether two paths lead to one file.
static bool same_file(const char *path, const char *other) {
    char *first = normalized_path(path);
    char *second = normalized_path(other);
    bool same = strcmp(first, second) == 0;
    free(first);
    free(second);
#ifndef DESTRIER_WINDOWS
    struct stat one;
    struct stat two;
    same = same || (stat(path, &one) == 0 && stat(other, &two) == 0 && one.st_dev == two.st_dev &&
                    one.st_ino == two.st_ino);
#endif
    return same;
}

// NULL on success, or an error message. Copies a file a piece at a time,
// with its permissions; a file already at `to` is replaced.
String *destrier_copy_file(String *path, String *to) {
    if (current_group != NULL) {
        // The copy is staged as any write is.
        String *error = NULL;
        String *contents = destrier_read_bytes(path, &error);
        if (contents == NULL) {
            return error;
        }
        error = destrier_write_file(to, contents);
        destrier_release(contents);
        return error;
    }
    struct stat information;
    if (stat(path->bytes, &information) != 0) {
        return string_from_c(strerror(errno));
    }
    if (S_ISDIR(information.st_mode)) {
        return string_from_c(strerror(EISDIR));
    }
    if (same_file(path->bytes, to->bytes)) {
        return NULL;
    }
    FILE *from = fopen(path->bytes, "rb");
    if (from == NULL) {
        return string_from_c(strerror(errno));
    }
    FILE *file = fopen(to->bytes, "wb");
    if (file == NULL) {
        int saved = errno;
        fclose(from);
        return string_from_c(strerror(saved));
    }
    enum { PIECE = 1 << 16 };
    char *piece = allocate_bytes(PIECE);
    size_t length;
    int problem = 0;
    while (problem == 0 && (length = fread(piece, 1, PIECE, from)) > 0) {
        if (fwrite(piece, 1, length, file) != length) {
            problem = errno != 0 ? errno : EIO;
        }
    }
    if (problem == 0 && ferror(from)) {
        problem = errno != 0 ? errno : EIO;
    }
    free(piece);
    fclose(from);
    if (fclose(file) != 0 && problem == 0) {
        problem = errno;
    }
#if !defined(DESTRIER_WINDOWS) && !defined(DESTRIER_WEB)
    if (problem == 0) {
        chmod(to->bytes, information.st_mode & 0777);
    }
#endif
    return problem == 0 ? NULL : string_from_c(strerror(problem));
}

// NULL on success, or an error message. Moves (or renames) a file or a
// folder; a file already at `to` is replaced.
String *destrier_move_file(String *path, String *to) {
    if (current_group != NULL) {
        struct stat information;
        if (staged_file(path->bytes) == NULL && stat(path->bytes, &information) == 0 &&
            S_ISDIR(information.st_mode)) {
            return string_from_c("a folder cannot be moved inside an atomic block");
        }
        char *first = normalized_path(path->bytes);
        char *second = normalized_path(to->bytes);
        bool same = strcmp(first, second) == 0;
        free(first);
        free(second);
        String *error = NULL;
        if (same) {
            return destrier_file_exists(path) ? NULL : string_from_c(strerror(ENOENT));
        }
        error = destrier_copy_file(path, to);
        return error != NULL ? error : destrier_delete_file(path);
    }
    if (rename(path->bytes, to->bytes) == 0) {
        return NULL;
    }
    if (errno != EXDEV) {
        return string_from_c(strerror(errno));
    }
    // To another disk: copied, then deleted.
    String *error = destrier_copy_file(path, to);
    return error != NULL ? error : destrier_delete_file(path);
}

// NULL on success, or an error message. Creates the missing folders on the
// way, like `mkdir -p`; a folder that is already there is fine.
String *destrier_create_folder(String *path) {
    char *copy = copy_text(path->bytes);
    size_t length = strlen(copy);
    for (size_t index = 1; index <= length; index++) {
        if (copy[index] != '/' && copy[index] != '\0') {
            continue;
        }
        char saved = copy[index];
#ifdef DESTRIER_WINDOWS
        // A drive (`C:`) is there, and Windows refuses to make it.
        if (index == 2 && copy[1] == ':') {
            continue;
        }
#endif
        copy[index] = '\0';
        if (mkdir(copy, 0777) == 0) {
            if (current_group != NULL) {
                add_folder(current_group, copy_text(copy));
            }
        } else if (errno != EEXIST) {
            int error = errno;
            free(copy);
            return string_from_c(strerror(error));
        } else if (saved == '\0') {
            struct stat information;
            if (stat(copy, &information) == 0 && !S_ISDIR(information.st_mode)) {
                free(copy);
                return string_from_c(strerror(ENOTDIR));
            }
        }
        copy[index] = saved;
    }
    free(copy);
    return NULL;
}

// NULL on success, or an error message. Deletes a folder and everything in
// it. Inside an atomic group the folder goes when the outermost group
// succeeds.
String *destrier_delete_folder(String *path) {
    struct stat information;
    if (lstat(path->bytes, &information) != 0) {
        return string_from_c(strerror(errno));
    }
    if (!S_ISDIR(information.st_mode)) {
        return string_from_c(strerror(ENOTDIR));
    }
    if (current_group != NULL) {
        add_deleted_folder(current_group, copy_text(path->bytes));
        return NULL;
    }
    if (remove_tree(path->bytes) != 0) {
        return string_from_c(strerror(errno));
    }
    return NULL;
}

// A new, empty folder of a name no one else has, in the system's temporary
// folder (`TMPDIR`, else /tmp), readable by this user only; NULL with
// `error` set when it cannot be made. Made inside an atomic group, it is
// removed again (when empty) if the group fails.
String *destrier_temporary_folder(String **error) {
    const char *base = getenv("TMPDIR");
#ifdef DESTRIER_WINDOWS
    // Windows names its temporary folder in TEMP.
    if (base == NULL || base[0] == '\0') {
        base = getenv("TEMP");
    }
#endif
    if (base == NULL || base[0] == '\0') {
        base = "/tmp";
    }
    size_t base_length = strlen(base);
    while (base_length > 1 && base[base_length - 1] == '/') {
        base_length--;
    }
    size_t length = base_length + 32;
    char *path = allocate_bytes(length);
    snprintf(path, length, "%.*s/destrier-XXXXXX", (int)base_length, base);
#ifdef DESTRIER_WEB
    errno = ENOSYS;
    if (true) {
#else
    if (mkdtemp(path) == NULL) {
#endif
        *error = string_from_c(strerror(errno));
        free(path);
        return NULL;
    }
    String *made = string_from_c(path);
    if (current_group != NULL) {
        add_folder(current_group, path);
    } else {
        free(path);
    }
    return made;
}

// 47 random bits from the system, to seed a generator.
int64_t destrier_system_seed(void) {
    uint64_t bits = 0;
    FILE *source = fopen("/dev/urandom", "rb");
    if (source == NULL || fread(&bits, sizeof bits, 1, source) != 1) {
        struct timespec now;
        clock_gettime(CLOCK_REALTIME, &now);
        bits = (uint64_t)now.tv_nsec * 6364136223846793005u + (uint64_t)now.tv_sec +
               (uint64_t)getpid();
    }
    if (source != NULL) {
        fclose(source);
    }
    return (int64_t)(bits >> 17);
}

// ----- Foreign functions -------------------------------------------------------
//
// Functions of C libraries declared in `foreign` blocks are called through
// small C functions the compiler writes for each program (src/foreign.rs),
// which use these to turn Destrier values into C values and back. Arguments
// are borrowed; results are owned. Every call can fail (`T ! ForeignError`):
// a function that cannot convert a value stores the message in `*failure`
// and returns false.

// The C integer types, numbered as the generated code numbers them.
enum {
    FOREIGN_INT8,
    FOREIGN_INT16,
    FOREIGN_INT32,
    FOREIGN_INT64,
    FOREIGN_UINT8,
    FOREIGN_UINT16,
    FOREIGN_UINT32,
    FOREIGN_UINT64,
    FOREIGN_SIZE,
};

static const char *const foreign_integer_names[] = {
    "Int8", "Int16", "Int32", "Int64", "UInt8", "UInt16", "UInt32", "UInt64", "Size",
};

// A failure's message.
String *destrier_foreign_failure(const char *message) {
    return string_from_c(message);
}

// The message for the `errno` a C function left.
String *destrier_foreign_errno(int64_t code) {
    return string_from_c(strerror((int)code));
}

// The bits of a C integer of type `kind` holding the number `word`. A
// number the type cannot hold fails the call: cut short, it would call the
// function with another number than the one written.
bool destrier_foreign_integer(int64_t word, int64_t kind, uint64_t *out, String **failure) {
    Magnitude number;
    magnitude_of(word, &number);
    bool fits = number.length <= 2;
    uint64_t size = number.length == 0   ? 0
                    : number.length == 1 ? number.limbs[0]
                                         : ((uint64_t)number.limbs[1] << 32) | number.limbs[0];
    int bits = 64;
    bool is_signed = kind <= FOREIGN_INT64;
    switch (kind) {
    case FOREIGN_INT8: case FOREIGN_UINT8: bits = 8; break;
    case FOREIGN_INT16: case FOREIGN_UINT16: bits = 16; break;
    case FOREIGN_INT32: case FOREIGN_UINT32: bits = 32; break;
    case FOREIGN_SIZE: bits = (int)(sizeof(size_t) * 8); break;
    default: break;
    }
    if (fits && is_signed) {
        uint64_t limit = (uint64_t)1 << (bits - 1);
        fits = number.negative ? size <= limit : size < limit;
    } else if (fits) {
        fits = !number.negative || size == 0;
        if (fits && bits < 64) {
            fits = size < ((uint64_t)1 << bits);
        }
    }
    if (!fits) {
        String *text = destrier_int_to_string(word);
        char message[256];
        snprintf(message, sizeof message, "%s does not fit in a C %s", text->bytes,
                 foreign_integer_names[kind]);
        destrier_release(text);
        *failure = string_from_c(message);
        return false;
    }
    *out = number.negative ? 0 - size : size;
    return true;
}

// The `Int` for the bits of a C integer of type `kind`.
int64_t destrier_foreign_int_result(uint64_t bits, int64_t kind) {
    if (kind <= FOREIGN_INT64) {
        return destrier_int_from_i64((int64_t)bits);
    }
    if (bits <= (uint64_t)SMALL_MAX) {
        return small_word((int64_t)bits);
    }
    uint32_t limbs[2] = {(uint32_t)bits, (uint32_t)(bits >> 32)};
    return make_int(false, limbs, 2);
}

// The text of a `String` argument for C (NULL for none). Text holding a NUL
// character fails the call: C would see only the part before it.
bool destrier_foreign_text(String *string, const char **out, String **failure) {
    if (string != NULL && (int64_t)strlen(string->bytes) != string->length) {
        *failure = string_from_c("the text holds a NUL character, which C would take as its end");
        return false;
    }
    *out = string == NULL ? NULL : string->bytes;
    return true;
}

// A `String` copied from C text, or NULL for a null pointer.
String *destrier_foreign_string(const char *text) {
    return text == NULL ? NULL : string_from_c(text);
}

// The object a handle's class holds: the pointer, and the C function to give
// it to once the handle is no longer used. Laid out like a String (an empty
// one), the type the class declares for it; nothing but these functions
// reads it.
typedef struct ForeignHandle {
    Object header;
    int64_t length;
    void *_Atomic pointer;
    void (*release)(void *);
} ForeignHandle;

static void drop_foreign_handle(Object *object) {
    ForeignHandle *handle = (ForeignHandle *)object;
    void *pointer = atomic_exchange(&handle->pointer, NULL);
    if (pointer != NULL) {
        handle->release(pointer);
    }
}

// A new handle for `pointer`, or NULL for a null pointer.
ForeignHandle *destrier_foreign_handle_new(void *pointer, void (*release)(void *)) {
    if (pointer == NULL) {
        return NULL;
    }
    ForeignHandle *handle = destrier_allocate((int64_t)sizeof(ForeignHandle), drop_foreign_handle);
    handle->length = 0;
    atomic_init(&handle->pointer, pointer);
    handle->release = release;
    return handle;
}

// The pointer of a handle argument (NULL for none). A handle used after
// `close()` fails the call rather than give C a pointer it freed.
bool destrier_foreign_handle_pointer(ForeignHandle *handle, const char *name, void **out,
                                     String **failure) {
    void *pointer = handle == NULL ? NULL : atomic_load(&handle->pointer);
    if (handle != NULL && pointer == NULL) {
        char message[256];
        snprintf(message, sizeof message, "the %s was used after it was closed", name);
        *failure = string_from_c(message);
        return false;
    }
    *out = pointer;
    return true;
}

// `close()` on a handle: releases the pointer now. Closing twice does
// nothing.
void destrier_foreign_handle_close(ForeignHandle *handle) {
    void *pointer = atomic_exchange(&handle->pointer, NULL);
    if (pointer != NULL) {
        handle->release(pointer);
    }
}

// ----- Values of any type ----------------------------------------------------

// How to copy and release one value of a type, generated by the compiler for
// each type that is stored in a list or passed through a generator. `retain`
// and `release` take a pointer to the value.
typedef struct TypeInfo {
    int64_t size;
    void (*retain)(void *value);
    void (*release)(void *value);
    // For a class whose `compare` looks at one or two `Int` fields first, in
    // this order: where they are in the object (0 for none), and whether
    // `compare` looks at nothing else (src/codegen/library.rs,
    // `leading_fields`). Maps read them instead of the key (`packed_key`).
    int64_t first;
    int64_t second;
    int64_t whole;
} TypeInfo;

// A function value: generated code calls `code` directly. The runtime calls
// it through an adapter generated per signature, which moves the arguments
// out of the given slots and stores the result.
typedef struct Closure {
    Object header;
    void *code;
} Closure;

typedef void (*Adapter0)(Closure *function, void *result);
typedef void (*Adapter1)(Closure *function, void *argument, void *result);
typedef void (*Adapter2)(Closure *function, void *first, void *second, void *result);
// The calls of a `map` or `filter` over a named function, compiled as one
// loop (codegen, `bulk_function`) so that the function is inlined into it:
// for each `index` from `from` to `to`, stores `index` at `next` (where a
// panic left off), calls the function with the argument at `arguments +
// index * argument_size` (retained first when `retain` is set: the
// argument stays where it is) and stores the result at `results + index *
// result_size`, as the adapter would.
typedef void (*Bulk)(Closure *function, char *arguments, int64_t argument_size, char *results,
                     int64_t result_size, int64_t from, int64_t to, volatile int64_t *next,
                     int64_t retain);

// ----- Lists -----------------------------------------------------------------

typedef struct List {
    Object header;
    int64_t length;
    const TypeInfo *element;
    _Alignas(8) char data[];  // at byte 32 on 32- and 64-bit targets alike
} List;

// A C array copied from a list of numbers (`List<Int32>` in a declaration):
// of C integers of type `kind`, of `float` (9) or `double` (10), or of the
// addresses of `Pointer` objects (11), in
// memory the caller frees after the call. A number the type cannot hold
// fails the call.
bool destrier_foreign_array(List *list, int64_t kind, void **out, String **failure) {
    int64_t length = list != NULL ? list->length : 0;
    static const size_t sizes[] = {1, 2, 4, 8, 1, 2, 4, 8, sizeof(size_t), sizeof(float), 8,
                                   sizeof(void *)};
    size_t size = sizes[kind];
    char *array = malloc(length > 0 ? (size_t)length * size : 1);
    if (array == NULL) {
        *failure = string_from_c("out of memory for the C array");
        return false;
    }
    for (int64_t index = 0; index < length; index++) {
        char *element = list->data + index * 8;
        char *slot = array + index * (int64_t)size;
        if (kind == 9 || kind == 10) {
            double value;
            memcpy(&value, element, 8);
            if (kind == 9) {
                float single = (float)value;
                memcpy(slot, &single, sizeof single);
            } else {
                memcpy(slot, &value, 8);
            }
            continue;
        }
        int64_t word;
        memcpy(&word, element, 8);
        if (kind == 11) {
            // The `address` of the `Pointer`, its only field.
            memcpy(&word, *(char **)element + sizeof(Object), 8);
        }
        uint64_t bits;
        if (!destrier_foreign_integer(word, kind == 11 ? 7 : kind, &bits, failure)) {
            free(array);
            return false;
        }
        // The low bytes, on the little-endian targets the runtime builds for.
        memcpy(slot, &bits, size);
    }
    *out = array;
    return true;
}

// Frees a C array made by `destrier_foreign_array` (its program may have
// a C function of its own named `free`).
void destrier_foreign_array_free(void *array) {
    free(array);
}


// Retains the value in `slot` (of the type `info` describes), without a
// call for the types the runtime knows.
static inline void slot_retain(const TypeInfo *info, void *slot) {
    if (info->retain == NULL) {
        return;
    }
    if (info->retain == destrier_retain_slot) {
        retain_object(*(Object **)slot);
    } else if (info->retain == destrier_retain_int_slot) {
        int64_t word = *(int64_t *)slot;
        if (!is_small(word) && word != 0) {
            retain_object((Object *)big_of(word));
        }
    } else {
        info->retain(slot);
    }
}

// Releases the value in `slot`, without a call for the types the runtime
// knows.
static inline void slot_release(const TypeInfo *info, void *slot) {
    if (info->release == destrier_release_slot) {
        release_object(*(Object **)slot);
    } else if (info->release == destrier_release_int_slot) {
        int64_t word = *(int64_t *)slot;
        if (!is_small(word) && word != 0) {
            release_object((Object *)big_of(word));
        }
    } else if (info->release != NULL) {
        info->release(slot);
    }
}

static void list_drop(Object *object) {
    List *list = (List *)object;
    if (list->element->release == NULL) {
        return;
    }
    if (list->element->release == destrier_release_int_slot) {
        const int64_t *words = (const int64_t *)list->data;
        for (int64_t index = 0; index < list->length; index++) {
            int64_t word = words[index];
            if (!is_small(word) && word != 0) {
                release_object((Object *)big_of(word));
            }
        }
        return;
    }
    if (list->element->release == destrier_release_slot) {
        Object **items = (Object **)list->data;
        for (int64_t index = 0; index < list->length; index++) {
            release_object(items[index]);
        }
        return;
    }
    for (int64_t index = 0; index < list->length; index++) {
        list->element->release(list->data + index * list->element->size);
    }
}

// A list with room for `length` elements, which the caller fills.
List *destrier_list_new(const TypeInfo *element, int64_t length) {
    List *list = destrier_allocate((int64_t)sizeof(List) + length * element->size, list_drop);
    list->length = length;
    list->element = element;
    return list;
}

static List *list_map_in_order(List *list, Closure *function, Adapter1 adapter,
                               const TypeInfo *result, Bulk bulk) {
    List *mapped = destrier_list_new(result, list->length);
    // Only count elements that exist, in case the function panics midway.
    mapped->length = 0;
    int64_t size = list->element->size;
    if (bulk != NULL) {
        bulk(function, list->data, size, mapped->data, result->size, 0, list->length,
             &mapped->length, 1);
        mapped->length = list->length;
        return mapped;
    }
    for (int64_t index = 0; index < list->length; index++) {
        char argument[size];
        memcpy(argument, list->data + index * size, (size_t)size);
        if (list->element->retain != NULL) {
            list->element->retain(argument);
        }
        adapter(function, argument, mapped->data + index * result->size);
        mapped->length = index + 1;
    }
    return mapped;
}

// The elements of `list` whose flag in `keep` is set, retained, in a new
// list.
static List *list_kept(List *list, const bool *keep) {
    const TypeInfo *element = list->element;
    List *kept = destrier_list_new(element, list->length);
    kept->length = 0;
    int64_t size = element->size;
    if (size == 8) {
        // One word each (Int, Float, any object): no copy of unknown size.
        const uint64_t *from = (const uint64_t *)list->data;
        uint64_t *to = (uint64_t *)kept->data;
        int64_t length = 0;
        uint64_t all = 1;
        for (int64_t index = 0; index < list->length; index++) {
            to[length] = from[index];
            all &= from[index];
            length += keep[index];
        }
        kept->length = length;
        // Small Ints (low bit set) hold nothing to retain.
        bool plain = element->retain == destrier_retain_int_slot && (all & 1);
        if (element->retain != NULL && !plain) {
            for (int64_t index = 0; index < length; index++) {
                slot_retain(element, &to[index]);
            }
        }
        return kept;
    }
    for (int64_t index = 0; index < list->length; index++) {
        if (!keep[index]) {
            continue;
        }
        char *slot = list->data + index * size;
        memcpy(kept->data + kept->length * size, slot, (size_t)size);
        slot_retain(element, slot);
        kept->length++;
    }
    return kept;
}

static List *list_filter_in_order(List *list, Closure *function, Adapter1 adapter) {
    const TypeInfo *element = list->element;
    int64_t size = element->size;
    List *kept = destrier_list_new(element, list->length);
    kept->length = 0;
    for (int64_t index = 0; index < list->length; index++) {
        char *slot = list->data + index * size;
        char argument[size];
        memcpy(argument, slot, (size_t)size);
        slot_retain(element, argument);
        bool keep = false;
        adapter(function, argument, &keep);
        if (keep) {
            memcpy(kept->data + kept->length * size, slot, (size_t)size);
            slot_retain(element, slot);
            kept->length++;
        }
    }
    return kept;
}

// `total` holds the owned starting value and receives the owned result.
void destrier_list_fold(List *list, void *total, Closure *function, Adapter2 adapter,
                       const TypeInfo *total_type) {
    int64_t size = list->element->size;
    for (int64_t index = 0; index < list->length; index++) {
        char item[size];
        memcpy(item, list->data + index * size, (size_t)size);
        if (list->element->retain != NULL) {
            list->element->retain(item);
        }
        char next[total_type->size];
        adapter(function, total, item, next);
        memcpy(total, next, (size_t)total_type->size);
    }
}

// ----- Library: strings ------------------------------------------------------
//
// Methods of built-in types (spec-questions item 64). Arguments are borrowed;
// results are owned. Positions are counted in characters (code points), as
// `length` counts them.

static inline bool is_continuation(char byte) {
    return ((unsigned char)byte & 0xC0) == 0x80;
}

// The byte offset of character `position`, or the string's byte length when
// the string has fewer characters.
static int64_t byte_offset(const String *string, int64_t position) {
    int64_t seen = 0;
    int64_t index = 0;
    // Whole words of 8 bytes, while character `position` starts after them.
    for (; index + 8 <= string->length; index += 8) {
        uint64_t word;
        memcpy(&word, string->bytes + index, 8);
        int64_t starts = starts_in_word(word);
        if (seen + starts > position) {
            break;
        }
        seen += starts;
    }
    for (; index < string->length; index++) {
        if (!is_continuation(string->bytes[index])) {
            if (seen == position) {
                return index;
            }
            seen++;
        }
    }
    return string->length;
}

static int64_t character_count(const char *bytes, int64_t length) {
    return utf8_characters(bytes, length);
}

// The byte offset of the first occurrence of `part` at or after `from`, or -1.
static int64_t find_bytes(const String *string, const String *part, int64_t from) {
    if (part->length == 0) {
        return from <= string->length ? from : -1;
    }
    // Only where the first byte matches is the rest compared: memchr finds
    // those many bytes at a time.
    char first = part->bytes[0];
    int64_t last = string->length - part->length;
    int64_t index = from;
    while (index <= last) {
        const char *found = memchr(string->bytes + index, first, (size_t)(last - index + 1));
        if (found == NULL) {
            return -1;
        }
        index = found - string->bytes;
        if (memcmp(found + 1, part->bytes + 1, (size_t)part->length - 1) == 0) {
            return index;
        }
        index++;
    }
    return -1;
}

static String *string_retained(String *string) {
    destrier_retain(string);
    return string;
}

bool destrier_string_contains(String *string, String *part) {
    return find_bytes(string, part, 0) >= 0;
}

bool destrier_string_starts_with(String *string, String *prefix) {
    return prefix->length <= string->length &&
           memcmp(string->bytes, prefix->bytes, (size_t)prefix->length) == 0;
}

bool destrier_string_ends_with(String *string, String *suffix) {
    return suffix->length <= string->length &&
           memcmp(string->bytes + string->length - suffix->length, suffix->bytes,
                  (size_t)suffix->length) == 0;
}

// The character position of the first occurrence, or -1.
int64_t destrier_string_index_of(String *string, String *part) {
    int64_t offset = find_bytes(string, part, 0);
    return offset < 0 ? -1 : character_count(string->bytes, offset);
}

// A list of strings that grows as pieces are added.
typedef struct Pieces {
    List *list;
    int64_t capacity;
} Pieces;

// One string for each ASCII character, never freed (a count below zero, like
// a literal's): text split into characters, the common case of parsers
// written in Destrier, then allocates nothing per character.
typedef struct AsciiString {
    Object header;
    int64_t length;
    char bytes[2];
} AsciiString;
static AsciiString ascii_strings[128];
_Static_assert(offsetof(AsciiString, bytes) == offsetof(String, bytes),
               "an ASCII string is laid out like any string");

__attribute__((constructor)) static void make_ascii_strings(void) {
    for (int code = 0; code < 128; code++) {
        atomic_init(&ascii_strings[code].header.count, -1);
        ascii_strings[code].header.drop = NULL;
        ascii_strings[code].length = 1;
        ascii_strings[code].bytes[0] = (char)code;
        ascii_strings[code].bytes[1] = '\0';
    }
}

// Adds a string the caller made or retained.
static void pieces_add_string(Pieces *pieces, const TypeInfo *info, String *piece) {
    if (pieces->list == NULL || pieces->list->length == pieces->capacity) {
        int64_t capacity = pieces->capacity == 0 ? 8 : pieces->capacity * 2;
        if (pieces->list == NULL) {
            pieces->list = destrier_list_new(info, capacity);
            pieces->list->length = 0;
        } else {
            // Nothing else holds the list yet: it grows where it is when
            // the allocator has room.
            pieces->list = object_resize(pieces->list, sizeof(List) + (size_t)capacity * sizeof(String *));
        }
        pieces->capacity = capacity;
    }
    memcpy(pieces->list->data + pieces->list->length * (int64_t)sizeof(String *), &piece,
           sizeof(String *));
    pieces->list->length++;
}

static void pieces_add(Pieces *pieces, const TypeInfo *info, const char *bytes, int64_t length) {
    String *piece = length == 1 && (unsigned char)bytes[0] < 0x80
                        ? (String *)&ascii_strings[(unsigned char)bytes[0]]
                        : destrier_string_new(bytes, length);
    pieces_add_string(pieces, info, piece);
}

static List *pieces_finish(Pieces *pieces, const TypeInfo *info) {
    if (pieces->list == NULL) {
        List *empty = destrier_list_new(info, 0);
        return empty;
    }
    return pieces->list;
}

// Counted first, so the list is made once at its size (a megabyte of text is
// a million characters: growing the list by doubling copied it 20 times).
List *destrier_string_characters(String *string, const TypeInfo *info) {
    int64_t count = character_count(string->bytes, string->length);
    List *list = destrier_list_new(info, count);
    String **items = (String **)list->data;
    const unsigned char *bytes = (const unsigned char *)string->bytes;
    int64_t start = 0;
    int64_t index = 0;
    for (; index < count && start < string->length; index++) {
        if (bytes[start] < 0x80) {
            items[index] = (String *)&ascii_strings[bytes[start]];
            start++;
            continue;
        }
        int64_t end = start + 1;
        while (end < string->length && is_continuation(string->bytes[end])) {
            end++;
        }
        items[index] = destrier_string_new(string->bytes + start, end - start);
        start = end;
    }
    list->length = index;
    return list;
}

// Splits at every occurrence of `separator`; an empty separator splits into
// characters.
List *destrier_string_split(String *string, String *separator, const TypeInfo *info) {
    if (separator->length == 0) {
        return destrier_string_characters(string, info);
    }
    Pieces pieces = {0};
    int64_t start = 0;
    for (;;) {
        int64_t found = find_bytes(string, separator, start);
        if (found < 0) {
            pieces_add(&pieces, info, string->bytes + start, string->length - start);
            break;
        }
        pieces_add(&pieces, info, string->bytes + start, found - start);
        start = found + separator->length;
    }
    return pieces_finish(&pieces, info);
}

// Splits at "\n" (and "\r\n"); a final line break does not start another line.
List *destrier_string_lines(String *string, const TypeInfo *info) {
    Pieces pieces = {0};
    int64_t start = 0;
    while (start < string->length) {
        const char *found =
            memchr(string->bytes + start, '\n', (size_t)(string->length - start));
        int64_t end = found != NULL ? found - string->bytes : string->length;
        int64_t stop = end;
        if (stop > start && string->bytes[stop - 1] == '\r') {
            stop--;
        }
        pieces_add(&pieces, info, string->bytes + start, stop - start);
        start = end + 1;
    }
    return pieces_finish(&pieces, info);
}

// How many lines `destrier_string_lines` gives, for `text.lines().length()`.
int64_t destrier_string_count_lines(String *string) {
    int64_t count = 0;
    const char *at = string->bytes;
    const char *end = at + string->length;
    while (at < end) {
        const char *found = memchr(at, '\n', (size_t)(end - at));
        count++;
        if (found == NULL) {
            break;
        }
        at = found + 1;
    }
    return count;
}

static bool is_space(unsigned char byte) {
    return byte == ' ' || byte == '\t' || byte == '\n' || byte == '\r' || byte == '\v' ||
           byte == '\f';
}

// The words of the string: the pieces between runs of white space, without
// empty ones.
List *destrier_string_words(String *string, const TypeInfo *info) {
    Pieces pieces = {0};
    int64_t start = 0;
    while (start < string->length) {
        while (start < string->length && is_space((unsigned char)string->bytes[start])) {
            start++;
        }
        int64_t end = start;
        while (end < string->length && !is_space((unsigned char)string->bytes[end])) {
            end++;
        }
        if (end > start) {
            pieces_add(&pieces, info, string->bytes + start, end - start);
        }
        start = end;
    }
    return pieces_finish(&pieces, info);
}

// How many words `destrier_string_words` gives, for `text.words().length()`:
// each byte that is not white space after one that is, or at the start.
int64_t destrier_string_count_words(String *string) {
    int64_t count = 0;
    int64_t index = 0;
#if defined(__SSE2__)
    // Sixteen bytes at a time: a bit for each that is white space (9 to 13
    // and 32), and the bit before it from the byte before.
    unsigned before = 1;
    const __m128i space = _mm_set1_epi8(' ');
    const __m128i shift = _mm_set1_epi8((char)(127 - 13));
    const __m128i least = _mm_set1_epi8((char)(127 - 5));
    for (; index + 16 <= string->length; index += 16) {
        __m128i bytes = _mm_loadu_si128((const __m128i *)(string->bytes + index));
        // 9 to 13 land on 123 to 127, the highest signed bytes there are.
        __m128i blank = _mm_or_si128(_mm_cmpeq_epi8(bytes, space),
                                     _mm_cmpgt_epi8(_mm_add_epi8(bytes, shift), least));
        unsigned spaces = (unsigned)_mm_movemask_epi8(blank);
        count += __builtin_popcount(~spaces & ((spaces << 1) | before) & 0xFFFF);
        before = spaces >> 15;
    }
    bool blank_before = before != 0;
#else
    bool blank_before = true;
#endif
    for (; index < string->length; index++) {
        bool blank = is_space((unsigned char)string->bytes[index]);
        count += blank_before && !blank;
        blank_before = blank;
    }
    return count;
}

// `mode`: 0 both ends, 1 the start, 2 the end.
String *destrier_string_trim(String *string, int64_t mode) {
    int64_t start = 0;
    int64_t end = string->length;
    if (mode != 2) {
        while (start < end && is_space((unsigned char)string->bytes[start])) {
            start++;
        }
    }
    if (mode != 1) {
        while (end > start && is_space((unsigned char)string->bytes[end - 1])) {
            end--;
        }
    }
    if (start == 0 && end == string->length) {
        return string_retained(string);
    }
    return destrier_string_new(string->bytes + start, end - start);
}

// Decodes one UTF-8 character at `bytes`, storing its byte length.
static uint32_t decode_character(const char *bytes, int64_t available, int64_t *length) {
    unsigned char first = (unsigned char)bytes[0];
    int64_t count = first < 0x80 ? 1 : first < 0xE0 ? 2 : first < 0xF0 ? 3 : 4;
    if (count > available) {
        count = available;
    }
    uint32_t code = count == 1 ? first : count == 2 ? first & 0x1F : count == 3 ? first & 0x0F
                                                                                 : first & 0x07;
    for (int64_t index = 1; index < count; index++) {
        code = (code << 6) | ((unsigned char)bytes[index] & 0x3F);
    }
    *length = count;
    return code;
}

static int64_t encode_character(uint32_t code, char *out) {
    if (code < 0x80) {
        out[0] = (char)code;
        return 1;
    }
    if (code < 0x800) {
        out[0] = (char)(0xC0 | (code >> 6));
        out[1] = (char)(0x80 | (code & 0x3F));
        return 2;
    }
    if (code < 0x10000) {
        out[0] = (char)(0xE0 | (code >> 12));
        out[1] = (char)(0x80 | ((code >> 6) & 0x3F));
        out[2] = (char)(0x80 | (code & 0x3F));
        return 3;
    }
    out[0] = (char)(0xF0 | (code >> 18));
    out[1] = (char)(0x80 | ((code >> 12) & 0x3F));
    out[2] = (char)(0x80 | ((code >> 6) & 0x3F));
    out[3] = (char)(0x80 | (code & 0x3F));
    return 4;
}

// Simple one-to-one case mapping for Latin, Greek and Cyrillic letters. In
// Latin Extended-A, pairs sit side by side; `shifted` marks the stretches
// where the capital letter is the odd one.
static uint32_t change_case(uint32_t code, bool upper) {
    if (upper) {
        if ((code >= 'a' && code <= 'z') || (code >= 0xE0 && code <= 0xFE && code != 0xF7) ||
            (code >= 0x3B1 && code <= 0x3C9 && code != 0x3C2) || (code >= 0x430 && code <= 0x44F)) {
            return code - 0x20;
        }
        if (code >= 0x450 && code <= 0x45F) {
            return code - 0x50;
        }
        if (code >= 0x100 && code <= 0x17F && code != 0x130 && code != 0x131 && code != 0x138 &&
            code != 0x149 && code != 0x17F) {
            bool shifted = (code >= 0x139 && code <= 0x148) || (code >= 0x179 && code <= 0x17E);
            if (shifted ? (code % 2 == 0) : (code % 2 == 1)) {
                return code - 1;
            }
        }
        if (code == 0xFF) {
            return 0x178;
        }
        return code;
    }
    if (code == 0x178) {
        return 0xFF;
    }
    if ((code >= 'A' && code <= 'Z') || (code >= 0xC0 && code <= 0xDE && code != 0xD7) ||
        (code >= 0x391 && code <= 0x3A9 && code != 0x3A2) || (code >= 0x410 && code <= 0x42F)) {
        return code + 0x20;
    }
    if (code >= 0x400 && code <= 0x40F) {
        return code + 0x50;
    }
    if (code >= 0x100 && code <= 0x17F && code != 0x130 && code != 0x131 && code != 0x138 &&
        code != 0x149 && code != 0x17F) {
        bool shifted = (code >= 0x139 && code <= 0x148) || (code >= 0x179 && code <= 0x17E);
        if (shifted ? (code % 2 == 1) : (code % 2 == 0)) {
            return code + 1;
        }
    }
    return code;
}

// The length in bytes of the start of `string` (from `at`) that is `part`
// ignoring the case of the letters `lowercase` changes, or -1: the two are
// compared a character at a time in lowercase.
static int64_t match_ignoring_case(String *string, int64_t at, String *part) {
    int64_t start = at;
    int64_t in_part = 0;
    while (in_part < part->length) {
        if (at >= string->length) {
            return -1;
        }
        int64_t length;
        int64_t part_length;
        uint32_t mine = decode_character(string->bytes + at, string->length - at, &length);
        uint32_t theirs =
            decode_character(part->bytes + in_part, part->length - in_part, &part_length);
        if (change_case(mine, false) != change_case(theirs, false)) {
            return -1;
        }
        at += length > 0 ? length : 1;
        in_part += part_length > 0 ? part_length : 1;
    }
    return at - start;
}

bool destrier_string_icontains(String *string, String *part) {
    if (part->length == 0) {
        return true;
    }
    for (int64_t start = 0; start < string->length;) {
        if (match_ignoring_case(string, start, part) >= 0) {
            return true;
        }
        int64_t length;
        decode_character(string->bytes + start, string->length - start, &length);
        start += length > 0 ? length : 1;
    }
    return false;
}

bool destrier_string_istarts_with(String *string, String *prefix) {
    return match_ignoring_case(string, 0, prefix) >= 0;
}

// Tries each character boundary from which the rest of `string` is `suffix`.
bool destrier_string_iends_with(String *string, String *suffix) {
    if (suffix->length == 0) {
        return true;
    }
    for (int64_t start = 0; start < string->length;) {
        if (match_ignoring_case(string, start, suffix) == string->length - start) {
            return true;
        }
        int64_t length;
        decode_character(string->bytes + start, string->length - start, &length);
        start += length > 0 ? length : 1;
    }
    return false;
}

String *destrier_string_case(String *string, int64_t upper) {
    // ASCII text keeps its length: each byte is mapped in place.
    int64_t ascii = 0;
    while (ascii < string->length && (unsigned char)string->bytes[ascii] < 0x80) {
        ascii++;
    }
    if (ascii == string->length) {
        String *result = destrier_allocate((int64_t)sizeof(String) + string->length + 1, NULL);
        result->length = string->length;
        char from = upper ? 'a' : 'A';
        for (int64_t index = 0; index < string->length; index++) {
            char byte = string->bytes[index];
            // Flips the case bit of letters in the range.
            result->bytes[index] = (char)((unsigned char)(byte - from) < 26 ? byte ^ 0x20 : byte);
        }
        result->bytes[string->length] = '\0';
        return result;
    }
    // A changed letter never needs more bytes than it had, except ÿ to Ÿ (2
    // bytes each); a buffer twice as long is always enough.
    char *buffer = allocate_bytes((size_t)string->length * 2 + 1);
    int64_t written = 0;
    int64_t index = 0;
    while (index < string->length) {
        int64_t length;
        uint32_t code = decode_character(string->bytes + index, string->length - index, &length);
        written += encode_character(change_case(code, upper != 0), buffer + written);
        index += length;
    }
    String *result = destrier_string_new(buffer, written);
    free(buffer);
    return result;
}

// `destrier_string_case` for a string whose reference the caller hands
// over: when nothing else holds it and it is ASCII, its letters change in
// place (`text.replace(...).uppercase()` makes one string, not two).
String *destrier_string_case_owned(String *string, int64_t upper) {
    if (atomic_load_explicit(&string->header.count, memory_order_acquire) == 1) {
        int64_t ascii = 0;
        while (ascii < string->length && (unsigned char)string->bytes[ascii] < 0x80) {
            ascii++;
        }
        if (ascii == string->length) {
            char from = upper ? 'a' : 'A';
            for (int64_t index = 0; index < string->length; index++) {
                char byte = string->bytes[index];
                string->bytes[index] = (char)((unsigned char)(byte - from) < 26 ? byte ^ 0x20 : byte);
            }
            return string;
        }
    }
    String *result = destrier_string_case(string, upper);
    destrier_release(string);
    return result;
}

// Every occurrence of `old` replaced by `new`; an empty `old` changes nothing.
String *destrier_string_replace(String *string, String *old, String *new) {
    int64_t first = old->length == 0 ? -1 : find_bytes(string, old, 0);
    if (first < 0) {
        return string_retained(string);
    }
    // Where the first ones are is kept, so that most texts are looked
    // through once.
    int64_t places[32];
    int64_t count = 0;
    for (int64_t at = first; at >= 0; at = find_bytes(string, old, at + old->length)) {
        if (count < 32) {
            places[count] = at;
        }
        count++;
    }
    int64_t length = string->length + count * (new->length - old->length);
    String *result = destrier_allocate((int64_t)sizeof(String) + length + 1, NULL);
    result->length = length;
    int64_t from = 0;
    int64_t written = 0;
    for (int64_t index = 0; index < count; index++) {
        int64_t at = index < 32 ? places[index] : find_bytes(string, old, from);
        memcpy(result->bytes + written, string->bytes + from, (size_t)(at - from));
        written += at - from;
        memcpy(result->bytes + written, new->bytes, (size_t)new->length);
        written += new->length;
        from = at + old->length;
    }
    memcpy(result->bytes + written, string->bytes + from, (size_t)(string->length - from));
    result->bytes[length] = '\0';
    return result;
}

// The string `times` times over; none for zero or less.
String *destrier_string_repeat(String *string, int64_t times) {
    if (times <= 0 || string->length == 0) {
        return destrier_string_new("", 0);
    }
    if (times == 1) {
        return string_retained(string);
    }
    if (string->length > INT64_MAX / 2 / times) {
        out_of_memory();
    }
    int64_t length = string->length * times;
    String *result = destrier_allocate((int64_t)sizeof(String) + length + 1, NULL);
    result->length = length;
    for (int64_t index = 0; index < times; index++) {
        memcpy(result->bytes + index * string->length, string->bytes, (size_t)string->length);
    }
    result->bytes[length] = '\0';
    return result;
}

// The string made `width` characters long by adding characters of `fill`,
// taken in order and repeated as needed, before it (`at_start`) or after it.
// A string already that long, or an empty `fill`, comes back unchanged.
String *destrier_string_pad(String *string, int64_t width, String *fill, int64_t at_start) {
    int64_t length = destrier_string_length(string);
    int64_t fill_characters = destrier_string_length(fill);
    if (length >= width || fill_characters == 0) {
        return string_retained(string);
    }
    int64_t missing = width - length;
    // Bytes of the padding: whole copies of `fill`, then its first characters.
    int64_t whole = missing / fill_characters;
    int64_t rest = missing % fill_characters;
    int64_t rest_bytes = 0;
    for (int64_t seen = 0; seen < rest; rest_bytes++) {
        if (rest_bytes + 1 >= fill->length || !is_continuation(fill->bytes[rest_bytes + 1])) {
            seen++;
        }
    }
    if (whole > (INT64_MAX / 2 - string->length) / (fill->length > 0 ? fill->length : 1)) {
        out_of_memory();
    }
    int64_t padding = whole * fill->length + rest_bytes;
    int64_t total = string->length + padding;
    String *result = destrier_allocate((int64_t)sizeof(String) + total + 1, NULL);
    result->length = total;
    char *out = result->bytes;
    if (!at_start) {
        memcpy(out, string->bytes, (size_t)string->length);
        out += string->length;
    }
    for (int64_t index = 0; index < whole; index++) {
        memcpy(out, fill->bytes, (size_t)fill->length);
        out += fill->length;
    }
    memcpy(out, fill->bytes, (size_t)rest_bytes);
    out += rest_bytes;
    if (at_start) {
        memcpy(out, string->bytes, (size_t)string->length);
    }
    result->bytes[total] = '\0';
    return result;
}

// Characters from `start` up to (not including) `end`, both clamped to the
// string.
String *destrier_string_slice(String *string, int64_t start, int64_t end) {
    if (start < 0) {
        start = 0;
    }
    if (end <= start) {
        return destrier_string_new("", 0);
    }
    int64_t first = byte_offset(string, start);
    int64_t last = byte_offset(string, end);
    if (first == 0 && last == string->length) {
        return string_retained(string);
    }
    return destrier_string_new(string->bytes + first, last - first);
}

// ----- Library: bytes --------------------------------------------------------

// `Bytes` values are `String` objects whose bytes need not be UTF-8: the
// same layout, counting, equality and joining. Positions count bytes.

static int64_t clamp_position(int64_t position, int64_t length) {
    return position < 0 ? 0 : position > length ? length : position;
}

// The byte at `index` (0 to 255), or -1 past either end.
int64_t destrier_bytes_get(String *bytes, int64_t index) {
    if (index < 0 || index >= bytes->length) {
        return -1;
    }
    return (unsigned char)bytes->bytes[index];
}

// Bytes from `start` up to (not including) `end`, both clamped.
String *destrier_bytes_slice(String *bytes, int64_t start, int64_t end) {
    start = clamp_position(start, bytes->length);
    end = clamp_position(end, bytes->length);
    if (end <= start) {
        return destrier_string_new("", 0);
    }
    if (start == 0 && end == bytes->length) {
        return string_retained(bytes);
    }
    return destrier_string_new(bytes->bytes + start, end - start);
}

// The byte position of the first occurrence, or -1.
int64_t destrier_bytes_index_of(String *bytes, String *part) {
    return find_bytes(bytes, part, 0);
}

// Each byte as an `Int`.
List *destrier_bytes_to_list(String *bytes, const TypeInfo *info) {
    List *list = destrier_list_new(info, bytes->length);
    int64_t *items = (int64_t *)list->data;
    for (int64_t index = 0; index < bytes->length; index++) {
        items[index] = small_word((unsigned char)bytes->bytes[index]);
    }
    return list;
}

// A list of `Int`s as bytes, or NULL when one is not 0 to 255.
String *destrier_bytes_from_list(List *list) {
    const int64_t *items = (const int64_t *)list->data;
    char *buffer = allocate_bytes((size_t)list->length + 1);
    for (int64_t index = 0; index < list->length; index++) {
        int64_t word = items[index];
        if (!is_small(word) || small_value(word) < 0 || small_value(word) > 255) {
            free(buffer);
            return NULL;
        }
        buffer[index] = (char)small_value(word);
    }
    String *made = destrier_string_new(buffer, list->length);
    free(buffer);
    return made;
}

// `Bytes.from_int(value, size)`: the number on `size` bytes, the most
// significant first (or last, `little`); NULL when the number is negative
// or needs more bytes.
String *destrier_bytes_from_int(int64_t word, int64_t size, int64_t little) {
    Magnitude number;
    magnitude_of(word, &number);
    if (number.negative || size < 0) {
        return NULL;
    }
    int64_t needed = number.length * 4;
    while (needed > 0 &&
           ((number.limbs[(needed - 1) / 4] >> (((needed - 1) % 4) * 8)) & 0xff) == 0) {
        needed--;
    }
    if (needed > size) {
        return NULL;
    }
    char *buffer = allocate_bytes((size_t)size + 1);
    memset(buffer, 0, (size_t)size + 1);
    for (int64_t index = 0; index < needed; index++) {
        char byte = (char)((number.limbs[index / 4] >> ((index % 4) * 8)) & 0xff);
        buffer[little ? index : size - 1 - index] = byte;
    }
    String *made = destrier_string_new(buffer, size);
    free(buffer);
    return made;
}

// `bytes.to_int()`: the number the bytes write, the most significant first
// (or last, `little`); never negative, and 0 for no bytes.
int64_t destrier_bytes_to_int(String *bytes, int64_t little) {
    int64_t length = (bytes->length + 3) / 4 + 1;
    uint32_t *limbs = scratch(length);
    memset(limbs, 0, (size_t)length * sizeof(uint32_t));
    for (int64_t index = 0; index < bytes->length; index++) {
        // `index` counts from the least significant byte.
        unsigned char byte =
            (unsigned char)bytes->bytes[little ? index : bytes->length - 1 - index];
        limbs[index / 4] |= (uint32_t)byte << ((index % 4) * 8);
    }
    int64_t result = make_int(false, limbs, length);
    free(limbs);
    return result;
}

// `Bytes.join(pieces)`: the pieces one after another, copied once.
String *destrier_bytes_join(List *list) {
    String **pieces = (String **)list->data;
    int64_t total = 0;
    for (int64_t index = 0; index < list->length; index++) {
        total += pieces[index]->length;
    }
    char *buffer = allocate_bytes((size_t)total + 1);
    int64_t at = 0;
    for (int64_t index = 0; index < list->length; index++) {
        memcpy(buffer + at, pieces[index]->bytes, (size_t)pieces[index]->length);
        at += pieces[index]->length;
    }
    String *made = destrier_string_new(buffer, total);
    free(buffer);
    return made;
}

// The length of the UTF-8 sequence starting at `at`, or 0 when it is not
// one (overlong forms, surrogates and code points past U+10FFFF included).
static int64_t utf8_sequence(const unsigned char *bytes, int64_t at, int64_t length) {
    unsigned char first = bytes[at];
    if (first < 0x80) {
        return 1;
    }
    int64_t size;
    unsigned char low = 0x80, high = 0xBF;
    if (first >= 0xC2 && first <= 0xDF) {
        size = 2;
    } else if (first >= 0xE0 && first <= 0xEF) {
        size = 3;
        if (first == 0xE0) {
            low = 0xA0;
        } else if (first == 0xED) {
            high = 0x9F;
        }
    } else if (first >= 0xF0 && first <= 0xF4) {
        size = 4;
        if (first == 0xF0) {
            low = 0x90;
        } else if (first == 0xF4) {
            high = 0x8F;
        }
    } else {
        return 0;
    }
    if (at + size > length || bytes[at + 1] < low || bytes[at + 1] > high) {
        return 0;
    }
    for (int64_t next = 2; next < size; next++) {
        if ((bytes[at + next] & 0xC0) != 0x80) {
            return 0;
        }
    }
    return size;
}

// The position of the first byte that starts no UTF-8 character, or -1
// when the bytes are all UTF-8 text.
int64_t destrier_bytes_text_error(String *bytes) {
    const unsigned char *data = (const unsigned char *)bytes->bytes;
    for (int64_t at = 0; at < bytes->length;) {
        at += ascii_run(data + at, bytes->length - at);
        if (at == bytes->length) {
            break;
        }
        int64_t size = utf8_sequence(data, at, bytes->length);
        if (size == 0) {
            return at;
        }
        at += size;
    }
    return -1;
}

// Two lowercase hexadecimal digits per byte.
String *destrier_bytes_to_hex(String *bytes) {
    static const char digits[] = "0123456789abcdef";
    char *buffer = allocate_bytes((size_t)bytes->length * 2 + 1);
    for (int64_t index = 0; index < bytes->length; index++) {
        unsigned char byte = (unsigned char)bytes->bytes[index];
        buffer[2 * index] = digits[byte >> 4];
        buffer[2 * index + 1] = digits[byte & 15];
    }
    String *text = destrier_string_new(buffer, bytes->length * 2);
    free(buffer);
    return text;
}

static int hex_digit(char digit) {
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

// Hexadecimal text (either case, two digits per byte) as bytes, or NULL.
String *destrier_bytes_from_hex(String *text) {
    if (text->length % 2 != 0) {
        return NULL;
    }
    int64_t length = text->length / 2;
    char *buffer = allocate_bytes((size_t)length + 1);
    for (int64_t index = 0; index < length; index++) {
        int high = hex_digit(text->bytes[2 * index]);
        int low = hex_digit(text->bytes[2 * index + 1]);
        if (high < 0 || low < 0) {
            free(buffer);
            return NULL;
        }
        buffer[index] = (char)(high << 4 | low);
    }
    String *bytes = destrier_string_new(buffer, length);
    free(buffer);
    return bytes;
}

// Base64 (RFC 4648), padded; `url` picks the URL-safe alphabet, unpadded.
String *destrier_bytes_to_base64(String *bytes, int64_t url) {
    const char *alphabet =
        url ? "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"
            : "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    const unsigned char *data = (const unsigned char *)bytes->bytes;
    char *buffer = allocate_bytes((size_t)(bytes->length + 2) / 3 * 4 + 1);
    int64_t written = 0;
    for (int64_t at = 0; at < bytes->length; at += 3) {
        int64_t left = bytes->length - at;
        uint32_t group = (uint32_t)data[at] << 16;
        if (left > 1) {
            group |= (uint32_t)data[at + 1] << 8;
        }
        if (left > 2) {
            group |= data[at + 2];
        }
        buffer[written++] = alphabet[group >> 18 & 63];
        buffer[written++] = alphabet[group >> 12 & 63];
        if (left > 1) {
            buffer[written++] = alphabet[group >> 6 & 63];
        } else if (!url) {
            buffer[written++] = '=';
        }
        if (left > 2) {
            buffer[written++] = alphabet[group & 63];
        } else if (!url) {
            buffer[written++] = '=';
        }
    }
    String *text = destrier_string_new(buffer, written);
    free(buffer);
    return text;
}

static int base64_digit(char digit) {
    if (digit >= 'A' && digit <= 'Z') {
        return digit - 'A';
    }
    if (digit >= 'a' && digit <= 'z') {
        return digit - 'a' + 26;
    }
    if (digit >= '0' && digit <= '9') {
        return digit - '0' + 52;
    }
    if (digit == '+' || digit == '-') {
        return 62;
    }
    if (digit == '/' || digit == '_') {
        return 63;
    }
    return -1;
}

// Base64 in either alphabet, padded or not, as bytes, or NULL. Line breaks
// (as in MIME and PEM) are skipped.
String *destrier_bytes_from_base64(String *text) {
    char *buffer = allocate_bytes((size_t)text->length / 4 * 3 + 3);
    int64_t written = 0;
    uint32_t group = 0;
    int count = 0;
    int64_t at = 0;
    for (; at < text->length; at++) {
        char digit = text->bytes[at];
        if (digit == '\r' || digit == '\n') {
            continue;
        }
        if (digit == '=') {
            break;
        }
        int value = base64_digit(digit);
        if (value < 0) {
            free(buffer);
            return NULL;
        }
        group = group << 6 | (uint32_t)value;
        if (++count == 4) {
            buffer[written++] = (char)(group >> 16);
            buffer[written++] = (char)(group >> 8);
            buffer[written++] = (char)group;
            group = 0;
            count = 0;
        }
    }
    // Only padding may follow the digits.
    for (; at < text->length; at++) {
        char rest = text->bytes[at];
        if (rest != '=' && rest != '\r' && rest != '\n') {
            free(buffer);
            return NULL;
        }
    }
    if (count == 1) {
        free(buffer);
        return NULL;
    }
    if (count == 2) {
        buffer[written++] = (char)(group >> 4);
    } else if (count == 3) {
        buffer[written++] = (char)(group >> 10);
        buffer[written++] = (char)(group >> 2);
    }
    String *bytes = destrier_string_new(buffer, written);
    free(buffer);
    return bytes;
}

// Base32 (RFC 4648), padded.
String *destrier_bytes_to_base32(String *bytes) {
    const unsigned char *data = (const unsigned char *)bytes->bytes;
    char *buffer = allocate_bytes((size_t)(bytes->length + 4) / 5 * 8 + 1);
    int64_t written = 0;
    uint32_t group = 0;
    int bits = 0;
    for (int64_t at = 0; at < bytes->length; at++) {
        group = (group << 8 | data[at]) & 0xFFFF;
        bits += 8;
        while (bits >= 5) {
            bits -= 5;
            buffer[written++] = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567"[group >> bits & 31];
        }
    }
    if (bits > 0) {
        buffer[written++] = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567"[group << (5 - bits) & 31];
    }
    while (written % 8 != 0) {
        buffer[written++] = '=';
    }
    String *text = destrier_string_new(buffer, written);
    free(buffer);
    return text;
}

// Base32 in either case, padded or not, as bytes, or NULL. White space and
// dashes are skipped, since keys are often shown in groups.
String *destrier_bytes_from_base32(String *text) {
    char *buffer = allocate_bytes((size_t)text->length / 8 * 5 + 6);
    int64_t written = 0;
    uint32_t group = 0;
    int bits = 0;
    int count = 0;
    bool ended = false;
    for (int64_t at = 0; at < text->length; at++) {
        char digit = text->bytes[at];
        if (digit == ' ' || digit == '-' || digit == '\r' || digit == '\n') {
            continue;
        }
        if (digit == '=') {
            ended = true;
            continue;
        }
        int value = digit >= 'A' && digit <= 'Z'   ? digit - 'A'
                    : digit >= 'a' && digit <= 'z' ? digit - 'a'
                    : digit >= '2' && digit <= '7' ? digit - '2' + 26
                                                   : -1;
        if (value < 0 || ended) {
            free(buffer);
            return NULL;
        }
        group = (group << 5 | (uint32_t)value) & 0xFFFF;
        bits += 5;
        count = (count + 1) % 8;
        if (bits >= 8) {
            bits -= 8;
            buffer[written++] = (char)(group >> bits);
        }
    }
    // No number of bytes takes 1, 3 or 6 digits more than a whole group.
    if (count == 1 || count == 3 || count == 6) {
        free(buffer);
        return NULL;
    }
    String *bytes = destrier_string_new(buffer, written);
    free(buffer);
    return bytes;
}

// ----- Library: numbers ------------------------------------------------------

// An `Int` as a plain 64-bit number, saturated: used for positions and
// counts, where anything that large is past the end anyway.
int64_t destrier_int_clamp(int64_t word) {
    if (is_small(word)) {
        return small_value(word);
    }
    return big_of(word)->negative ? INT64_MIN : INT64_MAX;
}

int64_t destrier_int_absolute(int64_t word) {
    if (destrier_int_compare(word, small_word(0)) < 0) {
        return destrier_int_negate(word);
    }
    destrier_int_retain(word);
    return word;
}

// `base` to the power `exponent` (both borrowed), by squaring; `exponent`
// is not negative.
int64_t destrier_int_power(int64_t base, int64_t exponent) {
    int64_t count = destrier_int_clamp(exponent);
    int64_t result = small_word(1);
    int64_t square = base;
    destrier_int_retain(square);
    while (count > 0) {
        if (count & 1) {
            int64_t next = destrier_int_multiply(result, square);
            destrier_int_release(result);
            result = next;
        }
        count >>= 1;
        if (count > 0) {
            int64_t next = destrier_int_multiply(square, square);
            destrier_int_release(square);
            square = next;
        }
    }
    destrier_int_release(square);
    return result;
}

// A number as `length` limbs of two's complement, the form the operations
// on bits work in: a negative number has every bit above its own set.
static void twos_complement(const Magnitude *number, uint32_t *out, int64_t length) {
    for (int64_t index = 0; index < length; index++) {
        out[index] = index < number->length ? number->limbs[index] : 0;
    }
    if (number->negative) {
        uint64_t carry = 1;
        for (int64_t index = 0; index < length; index++) {
            uint64_t value = (uint64_t)(uint32_t)~out[index] + carry;
            out[index] = (uint32_t)value;
            carry = value >> 32;
        }
    }
}

// `a.bit_and(b)` (`operation` 0), `bit_or` (1) and `bit_xor` (2), on numbers
// of any size: a negative number counts as its two's complement with as
// many leading ones as needed, so `-1.bit_and(x)` is `x`.
int64_t destrier_int_bits(int64_t a, int64_t b, int64_t operation) {
    if (is_small(a) && is_small(b)) {
        int64_t x = small_value(a), y = small_value(b);
        return small_word(operation == 0 ? x & y : operation == 1 ? x | y : x ^ y);
    }
    Magnitude x, y;
    magnitude_of(a, &x);
    magnitude_of(b, &y);
    // One limb more than the longer one, for the sign.
    int64_t length = (x.length > y.length ? x.length : y.length) + 1;
    uint32_t *left = scratch(length);
    uint32_t *right = scratch(length);
    twos_complement(&x, left, length);
    twos_complement(&y, right, length);
    for (int64_t index = 0; index < length; index++) {
        left[index] = operation == 0   ? left[index] & right[index]
                      : operation == 1 ? left[index] | right[index]
                                       : left[index] ^ right[index];
    }
    bool negative = (left[length - 1] >> 31) != 0;
    if (negative) {
        // Back to a magnitude: invert and add one.
        uint64_t carry = 1;
        for (int64_t index = 0; index < length; index++) {
            uint64_t value = (uint64_t)(uint32_t)~left[index] + carry;
            left[index] = (uint32_t)value;
            carry = value >> 32;
        }
    }
    int64_t result = make_int(negative, left, length);
    free(left);
    free(right);
    return result;
}

// `a.shift_left(count)` (`left` not 0) and `a.shift_right(count)`: the
// number times, or divided by, 2 to the power `count`. A shift to the right
// rounds down, as on two's complement (`-5.shift_right(1)` is `-3`), and a
// negative count shifts the other way.
int64_t destrier_int_shift(int64_t a, int64_t count, int64_t left) {
    int64_t by = destrier_int_clamp(count);
    if (by < 0) {
        left = !left;
        by = by == INT64_MIN ? INT64_MAX : -by;
    }
    if (by == 0 || a == small_word(0)) {
        destrier_int_retain(a);
        return a;
    }
    if (left) {
        if (is_small(a) && by < 62) {
            int64_t value = small_value(a);
            if (value <= (SMALL_MAX >> by) && value >= (SMALL_MIN >> by)) {
                return small_word((int64_t)((uint64_t)value << by));
            }
        }
        // 2^33 bits are a gigabyte of number.
        if (by > ((int64_t)1 << 33)) {
            destrier_panic_text("shift_left: the number would not fit in memory");
        }
        Magnitude number;
        magnitude_of(a, &number);
        int64_t limbs = by / 32;
        int bits = (int)(by % 32);
        int64_t length = number.length + limbs + 1;
        uint32_t *out = scratch(length);
        memset(out, 0, (size_t)length * sizeof(uint32_t));
        for (int64_t index = 0; index < number.length; index++) {
            uint64_t moved = (uint64_t)number.limbs[index] << bits;
            out[index + limbs] |= (uint32_t)moved;
            out[index + limbs + 1] |= (uint32_t)(moved >> 32);
        }
        int64_t result = make_int(number.negative, out, length);
        free(out);
        return result;
    }
    if (is_small(a)) {
        int64_t value = small_value(a);
        return small_word(by >= 63 ? (value < 0 ? -1 : 0) : value >> by);
    }
    Magnitude number;
    magnitude_of(a, &number);
    int64_t limbs = by / 32;
    int bits = (int)(by % 32);
    if (limbs >= number.length) {
        return small_word(number.negative ? -1 : 0);
    }
    int64_t length = number.length - limbs;
    uint32_t *out = scratch(length + 1);
    bool lost = false;
    for (int64_t index = 0; index < limbs; index++) {
        lost = lost || number.limbs[index] != 0;
    }
    if (bits != 0 && (number.limbs[limbs] & (((uint32_t)1 << bits) - 1)) != 0) {
        lost = true;
    }
    for (int64_t index = 0; index < length; index++) {
        uint64_t pair = number.limbs[index + limbs];
        if (index + limbs + 1 < number.length) {
            pair |= (uint64_t)number.limbs[index + limbs + 1] << 32;
        }
        out[index] = (uint32_t)(pair >> bits);
    }
    out[length] = 0;
    // Rounding down moves a negative number one further from zero.
    if (number.negative && lost) {
        uint64_t carry = 1;
        for (int64_t index = 0; index <= length && carry != 0; index++) {
            uint64_t value = (uint64_t)out[index] + carry;
            out[index] = (uint32_t)value;
            carry = value >> 32;
        }
    }
    int64_t result = make_int(number.negative, out, length + 1);
    free(out);
    return result;
}

// The same digits on every system and in pages (math.c).
static double same_exp(double x);
static double same_log(double x);
static double same_log10(double x);
static double same_pow(double x, double y);
static double same_sin(double x);
static double same_cos(double x);
static double same_tan(double x);
static double same_asin(double x);
static double same_acos(double x);
static double same_atan(double x);
static double same_atan2(double y, double x);

// The angle of the point (x, y) from the x axis, in radians (-pi to pi).
double destrier_float_arc_tangent2(double y, double x) {
    return same_atan2(y, x);
}

// The larger (`want_larger`) or smaller of two numbers, retained.
int64_t destrier_int_pick(int64_t a, int64_t b, int64_t want_larger) {
    int64_t order = destrier_int_compare(a, b);
    int64_t picked = (want_larger ? order >= 0 : order <= 0) ? a : b;
    destrier_int_retain(picked);
    return picked;
}

// `operation`: 0 absolute, 1 square root, 2 floor, 3 ceiling, 4 round (half
// away from zero), then 5 sine, 6 cosine, 7 tangent, 8 arc sine, 9 arc
// cosine, 10 arc tangent (angles in radians), 11 e to the power, 12 natural
// logarithm, 13 base 10 logarithm.
double destrier_float_math(double value, int64_t operation) {
    switch (operation) {
    case 11:
        return same_exp(value);
    case 12:
        return same_log(value);
    case 13:
        return same_log10(value);
    case 5:
        return same_sin(value);
    case 6:
        return same_cos(value);
    case 7:
        return same_tan(value);
    case 8:
        return same_asin(value);
    case 9:
        return same_acos(value);
    case 10:
        return same_atan(value);
    case 0:
        return fabs(value);
    case 1:
        return sqrt(value);
    case 2:
        return floor(value);
    case 3:
        return ceil(value);
    default:
        return round(value);
    }
}

double destrier_float_power(double base, double exponent) {
    // A whole power of ten is the Float nearest to it, read as text: a
    // power worked out may miss by a unit in the last place, and powers of
    // ten are what `bignum` and rounding build on.
    if (base == 10.0 && exponent == floor(exponent) && fabs(exponent) <= 400) {
        char text[16];
        snprintf(text, sizeof text, "1e%d", (int)exponent);
        return strtod(text, NULL);
    }
    return same_pow(base, exponent);
}

// The larger or smaller of two numbers; NaN if either is NaN.
double destrier_float_pick(double a, double b, int64_t want_larger) {
    if (isnan(a) || isnan(b)) {
        return NAN;
    }
    return want_larger ? (a >= b ? a : b) : (a <= b ? a : b);
}

// ----- Library: folders -----------------------------------------------------

static int compare_names(const void *first, const void *second) {
    return strcmp(*(char *const *)first, *(char *const *)second);
}

static void add_name(char ***names, size_t *count, size_t *capacity, char *name) {
    for (size_t index = 0; index < *count; index++) {
        if (strcmp((*names)[index], name) == 0) {
            free(name);
            return;
        }
    }
    if (*count == *capacity) {
        *capacity = *capacity == 0 ? 16 : *capacity * 2;
        *names = realloc(*names, *capacity * sizeof(char *));
        if (*names == NULL) {
            out_of_memory();
        }
    }
    (*names)[(*count)++] = name;
}

static void remove_name(char **names, size_t *count, const char *name) {
    for (size_t index = 0; index < *count; index++) {
        if (strcmp(names[index], name) == 0) {
            free(names[index]);
            names[index] = names[--*count];
            return;
        }
    }
}

static const char *base_name(const char *path) {
    const char *slash = strrchr(path, '/');
    return slash == NULL ? path : slash + 1;
}

// Whether a normalized path is directly inside a normalized folder.
static bool directly_inside(const char *path, const char *folder) {
    size_t length = strlen(folder);
    if (strncmp(path, folder, length) != 0) {
        return false;
    }
    const char *rest = path + length;
    if (length > 1 || folder[0] != '/') {
        if (*rest != '/') {
            return false;
        }
        rest++;
    }
    return *rest != '\0' && strchr(rest, '/') == NULL;
}

// The names in a folder, sorted, or NULL with `*error` set. Inside a group,
// files the group wrote or deleted show as the group sees them.
List *destrier_list_folder(String *path, const TypeInfo *info, String **error) {
    DIR *folder = opendir(path->bytes);
    if (folder == NULL) {
        *error = string_from_c(strerror(errno));
        return NULL;
    }
    char **names = NULL;
    size_t count = 0;
    size_t capacity = 0;
    struct dirent *entry;
    while ((entry = readdir(folder)) != NULL) {
        if (strcmp(entry->d_name, ".") == 0 || strcmp(entry->d_name, "..") == 0) {
            continue;
        }
        add_name(&names, &count, &capacity, copy_text(entry->d_name));
    }
    closedir(folder);
    if (current_group != NULL) {
        char *normalized = normalized_path(path->bytes);
        for (Group *group = current_group; group != NULL; group = group->parent) {
            for (Staged *staged = group->files; staged != NULL; staged = staged->next) {
                if (!directly_inside(staged->normalized, normalized)) {
                    continue;
                }
                remove_name(names, &count, base_name(staged->temporary));
                // The innermost group decides.
                if (find_staged(current_group, staged->normalized) != staged) {
                    continue;
                }
                if (staged->deleted) {
                    remove_name(names, &count, base_name(staged->normalized));
                } else {
                    add_name(&names, &count, &capacity, copy_text(base_name(staged->normalized)));
                }
            }
        }
        free(normalized);
    }
    qsort(names, count, sizeof(char *), compare_names);
    List *list = destrier_list_new(info, (int64_t)count);
    for (size_t index = 0; index < count; index++) {
        String *name = string_from_c(names[index]);
        memcpy(list->data + index * sizeof(String *), &name, sizeof(String *));
        free(names[index]);
    }
    free(names);
    return list;
}

// ----- Library: time zones --------------------------------------------------
//
// A zone is read from a TZif file (the system's zone database) into a list of
// Ints, so that the Destrier code of the `time` module can work out offsets
// without effects: [n, t1 .. tn, o0 .. on], where t1 < .. < tn are the
// moments (Unix seconds) the offset changes, o0 is the offset (seconds east
// of UTC) before t1 and oi the offset from ti on. The rule at the end of the
// file, for the years after its last transition, is expanded up to 2200.

typedef struct ZoneRule {
    int kind;  // 0: Mm.w.d, 1: Jn (1..365, no Feb 29), 2: n (0..365)
    int month, week, weekday, day;
    int64_t time;  // seconds after local midnight
} ZoneRule;

static int64_t days_from_civil(int64_t year, int64_t month, int64_t day) {
    year -= month <= 2;
    int64_t era = (year >= 0 ? year : year - 399) / 400;
    int64_t of_era = year - era * 400;
    int64_t of_year = (153 * (month + (month > 2 ? -3 : 9)) + 2) / 5 + day - 1;
    int64_t of_cycle = of_era * 365 + of_era / 4 - of_era / 100 + of_year;
    return era * 146097 + of_cycle - 719468;
}

static bool is_leap(int64_t year) {
    return (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
}

static int days_in_month(int64_t year, int month) {
    static const int days[] = {31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31};
    return month == 2 && is_leap(year) ? 29 : days[month - 1];
}

static const char *zone_name_end(const char *p) {
    if (*p == '<') {
        const char *end = strchr(p, '>');
        return end == NULL ? NULL : end + 1;
    }
    const char *start = p;
    while ((*p >= 'A' && *p <= 'Z') || (*p >= 'a' && *p <= 'z')) {
        p++;
    }
    return p - start >= 3 ? p : NULL;
}

// [+-]hh[:mm[:ss]] in seconds; NULL on a malformed offset.
static const char *zone_offset(const char *p, int64_t *seconds) {
    int sign = 1;
    if (*p == '+' || *p == '-') {
        sign = *p == '-' ? -1 : 1;
        p++;
    }
    if (*p < '0' || *p > '9') {
        return NULL;
    }
    int64_t parts[3] = {0, 0, 0};
    for (int index = 0; index < 3; index++) {
        if (*p < '0' || *p > '9') {
            return NULL;
        }
        while (*p >= '0' && *p <= '9') {
            parts[index] = parts[index] * 10 + (*p++ - '0');
        }
        if (*p != ':' || index == 2) {
            break;
        }
        p++;
    }
    *seconds = sign * (parts[0] * 3600 + parts[1] * 60 + parts[2]);
    return p;
}

static const char *zone_rule(const char *p, ZoneRule *rule) {
    rule->time = 7200;
    if (*p == 'M') {
        rule->kind = 0;
        int values[3] = {0, 0, 0};
        p++;
        for (int index = 0; index < 3; index++) {
            if (*p < '0' || *p > '9') {
                return NULL;
            }
            while (*p >= '0' && *p <= '9') {
                values[index] = values[index] * 10 + (*p++ - '0');
            }
            if (index < 2) {
                if (*p != '.') {
                    return NULL;
                }
                p++;
            }
        }
        rule->month = values[0];
        rule->week = values[1];
        rule->weekday = values[2];
        if (rule->month < 1 || rule->month > 12 || rule->week < 1 || rule->week > 5 ||
            rule->weekday > 6) {
            return NULL;
        }
    } else {
        rule->kind = *p == 'J' ? 1 : 2;
        if (*p == 'J') {
            p++;
        }
        if (*p < '0' || *p > '9') {
            return NULL;
        }
        rule->day = 0;
        while (*p >= '0' && *p <= '9') {
            rule->day = rule->day * 10 + (*p++ - '0');
        }
    }
    if (*p == '/') {
        p = zone_offset(p + 1, &rule->time);
    }
    return p;
}

// The local moment (seconds since the epoch, as if local time were UTC) a
// rule names in a year.
static int64_t rule_moment(const ZoneRule *rule, int64_t year) {
    int64_t day;
    if (rule->kind == 0) {
        int64_t first = days_from_civil(year, rule->month, 1);
        // 1970-01-01 was a Thursday (4).
        int64_t weekday = ((first % 7) + 11) % 7;
        int64_t offset = (rule->weekday - weekday + 7) % 7 + (rule->week - 1) * 7;
        int last = days_in_month(year, rule->month);
        while (offset >= last) {
            offset -= 7;
        }
        day = first + offset;
    } else if (rule->kind == 1) {
        int64_t of_year = rule->day - 1;
        if (is_leap(year) && rule->day >= 60) {
            of_year++;
        }
        day = days_from_civil(year, 1, 1) + of_year;
    } else {
        day = days_from_civil(year, 1, 1) + rule->day;
    }
    return day * 86400 + rule->time;
}

typedef struct ZoneData {
    int64_t *moments;
    int64_t *offsets;  // count + 1
    size_t count;
    size_t capacity;
} ZoneData;

static void zone_add(ZoneData *zone, int64_t moment, int64_t offset) {
    if (zone->count > 0 && moment <= zone->moments[zone->count - 1]) {
        return;
    }
    if (zone->offsets[zone->count] == offset) {
        return;  // no change
    }
    if (zone->count + 1 >= zone->capacity) {
        zone->capacity = zone->capacity * 2 + 16;
        zone->moments = realloc(zone->moments, zone->capacity * sizeof(int64_t));
        zone->offsets = realloc(zone->offsets, (zone->capacity + 1) * sizeof(int64_t));
        if (zone->moments == NULL || zone->offsets == NULL) {
            out_of_memory();
        }
    }
    zone->moments[zone->count++] = moment;
    zone->offsets[zone->count] = offset;
}

static int64_t big_endian(const unsigned char *bytes, int size) {
    uint64_t value = 0;
    for (int index = 0; index < size; index++) {
        value = (value << 8) | bytes[index];
    }
    if (size == 4) {
        return (int32_t)(uint32_t)value;
    }
    return (int64_t)value;
}

// Applies the POSIX TZ rule `footer` from the year of `from` to 2200.
static bool zone_footer(ZoneData *zone, const char *footer, int64_t from) {
    const char *p = zone_name_end(footer);
    int64_t standard;
    if (p == NULL || (p = zone_offset(p, &standard)) == NULL) {
        return false;
    }
    standard = -standard;  // POSIX offsets count west
    if (*p == '\0') {
        zone_add(zone, from, standard);
        return true;
    }
    p = zone_name_end(p);
    if (p == NULL) {
        return false;
    }
    int64_t daylight = standard + 3600;
    if (*p != ',' && *p != '\0') {
        if ((p = zone_offset(p, &daylight)) == NULL) {
            return false;
        }
        daylight = -daylight;
    }
    ZoneRule start, end;
    if (*p != ',' || (p = zone_rule(p + 1, &start)) == NULL || *p != ',' ||
        (p = zone_rule(p + 1, &end)) == NULL) {
        return false;
    }
    int64_t year = 1970 + from / 31556952 - 1;
    for (; year <= 2200; year++) {
        int64_t begins = rule_moment(&start, year) - standard;
        int64_t ends = rule_moment(&end, year) - daylight;
        if (begins < ends) {
            if (begins > from) zone_add(zone, begins, daylight);
            if (ends > from) zone_add(zone, ends, standard);
        } else {
            // Southern hemisphere: daylight time spans the new year.
            if (ends > from) zone_add(zone, ends, standard);
            if (begins > from) zone_add(zone, begins, daylight);
        }
    }
    return true;
}

// The zone as the list `Zone` keeps (see `time.dst`), freeing `zone`.
static List *zone_list(ZoneData *zone, const TypeInfo *info) {
    size_t count = zone->count;
    List *list = destrier_list_new(info, (int64_t)(2 * count + 2));
    int64_t *words = (int64_t *)list->data;
    words[0] = (int64_t)count * 2 + 1;
    for (size_t index = 0; index < count; index++) {
        words[1 + index] = zone->moments[index] * 2 + 1;
    }
    for (size_t index = 0; index <= count; index++) {
        words[1 + count + index] = zone->offsets[index] * 2 + 1;
    }
    free(zone->moments);
    free(zone->offsets);
    return list;
}

#ifdef DESTRIER_WINDOWS
// Windows has no zone database in files, but Windows 10 (1903) and later
// carry ICU, with the same zones under the same names: `icu.dll`. Its
// functions are found when first needed.
typedef void *(*IcuOpen)(const uint16_t *, int32_t, const char *, int, int *);
typedef void (*IcuSetMillis)(void *, double, int *);
typedef int32_t (*IcuGet)(const void *, int, int *);
typedef int8_t (*IcuTransition)(const void *, int, double *, int *);
typedef int32_t (*IcuCanonical)(const uint16_t *, int32_t, uint16_t *, int32_t, int8_t *,
                                int *);
typedef int32_t (*IcuDefault)(uint16_t *, int32_t, int *);
typedef void (*IcuClose)(void *);

static struct {
    IcuOpen open_calendar;
    IcuSetMillis set_millis;
    IcuGet get;
    IcuTransition transition;
    IcuCanonical canonical;
    IcuDefault default_zone;
    IcuClose close;
} icu;

// Why the zones cannot come from ICU (NULL when they can, or before
// `icu_load`).
static const char *icu_missing;

static pthread_once_t icu_once = PTHREAD_ONCE_INIT;

static void icu_find(void);

// Zones are often loaded by several threads at once (independent
// statements run side by side): the functions are found once, before any
// of them is used.
static bool icu_load(void) {
    pthread_once(&icu_once, icu_find);
    return icu_missing == NULL;
}

static void icu_find(void) {
    // `icu.dll` from Windows 10 1903; `icuin.dll` before it.
    HMODULE library = LoadLibraryA("icu.dll");
    if (library == NULL) {
        library = LoadLibraryA("icuin.dll");
    }
    if (library == NULL) {
        icu_missing = "Windows keeps no time zone files, and this one has no ICU (icu.dll)";
        return;
    }
    static const char *const names[] = {
        "ucal_open", "ucal_setMillis", "ucal_get", "ucal_getTimeZoneTransitionDate",
        "ucal_getCanonicalTimeZoneID", "ucal_getDefaultTimeZone", "ucal_close",
    };
    void *found[7];
    for (int index = 0; index < 7; index++) {
        found[index] = (void *)GetProcAddress(library, names[index]);
        if (found[index] == NULL) {
            static char message[128];
            snprintf(message, sizeof message, "this Windows's ICU has no `%s`",
                     names[index]);
            icu_missing = message;
            return;
        }
    }
    icu.open_calendar = (IcuOpen)found[0];
    icu.set_millis = (IcuSetMillis)found[1];
    icu.get = (IcuGet)found[2];
    icu.transition = (IcuTransition)found[3];
    icu.canonical = (IcuCanonical)found[4];
    icu.default_zone = (IcuDefault)found[5];
    icu.close = (IcuClose)found[6];
}

// The offset from UTC, in seconds, where `calendar` stands.
static int64_t icu_offset(void *calendar, int *status) {
    // UCAL_ZONE_OFFSET and UCAL_DST_OFFSET, in milliseconds.
    return ((int64_t)icu.get(calendar, 15, status) + icu.get(calendar, 16, status)) / 1000;
}

// The zone `name` from ICU into `zone`; false when ICU is missing or does
// not know the zone.
static bool icu_zone(const char *name, ZoneData *zone) {
    uint16_t wide[128];
    int32_t length = 0;
    for (; name[length] != '\0'; length++) {
        if (length == 127 || (unsigned char)name[length] >= 128) {
            return false;
        }
        wide[length] = (uint16_t)name[length];
    }
    if (!icu_load()) {
        return false;
    }
    int status = 0;
    uint16_t canonical[128];
    int8_t system = 0;
    icu.canonical(wide, length, canonical, 128, &system, &status);
    if (status > 0 || !system) {
        return false;
    }
    void *calendar = icu.open_calendar(wide, length, "en_US", 1, &status);
    if (status > 0 || calendar == NULL) {
        return false;
    }
    // From 1800 to 2200, as the files and their rules give.
    double moment = -5364662400000.0;
    icu.set_millis(calendar, moment, &status);
    zone->offsets[0] = icu_offset(calendar, &status);
    for (int steps = 0; steps < 10000 && status <= 0; steps++) {
        double next = 0;
        if (!icu.transition(calendar, 0, &next, &status) || status > 0 ||
            next > 7258118400000.0) {
            break;
        }
        icu.set_millis(calendar, next, &status);
        zone_add(zone, (int64_t)(next / 1000), icu_offset(calendar, &status));
    }
    icu.close(calendar);
    return status <= 0;
}
#endif

// The zone in the TZif file at `path`, as described above, or NULL with
// `*error` set.
String *destrier_local_zone(void);

#ifdef __ANDROID__
// Android keeps every zone in one file, `tzdata`: a header ("tzdata2024a",
// then the offsets of its index, its data and its end, big-endian), an
// index of 52-byte entries (the name in 40 bytes, then its offset in the
// data and its length), and each zone's TZif bytes. The bytes of the zone
// `name`, or NULL.
static FILE *android_zone_file(const char *name, size_t *length) {
    static const char *const files[] = {"/apex/com.android.tzdata/etc/tz/tzdata",
                                        "/system/usr/share/zoneinfo/tzdata", NULL};
    for (int index = 0; files[index] != NULL; index++) {
        FILE *file = fopen(files[index], "rb");
        if (file == NULL) {
            continue;
        }
        unsigned char header[24];
        if (fread(header, 1, sizeof header, file) != sizeof header ||
            memcmp(header, "tzdata", 6) != 0) {
            fclose(file);
            continue;
        }
        int64_t index_at = big_endian(header + 12, 4);
        int64_t data_at = big_endian(header + 16, 4);
        fseek(file, (long)index_at, SEEK_SET);
        unsigned char entry[52];
        for (int64_t at = index_at; at + 52 <= data_at; at += 52) {
            if (fread(entry, 1, sizeof entry, file) != sizeof entry) {
                break;
            }
            if (strncmp((const char *)entry, name, 40) == 0 && strlen(name) < 40) {
                int64_t offset = big_endian(entry + 40, 4);
                *length = (size_t)big_endian(entry + 44, 4);
                fseek(file, (long)(data_at + offset), SEEK_SET);
                return file;
            }
        }
        fclose(file);
    }
    return NULL;
}
#endif

List *destrier_zone_data(String *path, const TypeInfo *info, String **error) {
#ifdef DESTRIER_WEB
    // In a page there are no zone files: the browser works out the zone's
    // changes (from 1970 to 2100) from its own database.
    const char *base = "/usr/share/zoneinfo/";
    if (strncmp(path->bytes, base, strlen(base)) == 0 || strcmp(path->bytes, "/etc/localtime") == 0) {
        String *named = strcmp(path->bytes, "/etc/localtime") == 0
                            ? destrier_local_zone()
                            : string_from_c(path->bytes + strlen(base));
        int32_t numbers = destrier_web_zone_changes(named->bytes, (int32_t)named->length);
        destrier_release(named);
        if (numbers < 2) {
            *error = string_from_c("the browser does not know this time zone");
            return NULL;
        }
        double *values = allocate_bytes((size_t)numbers * sizeof *values);
        destrier_web_zone_copy(values);
        List *list = destrier_list_new(info, numbers);
        int64_t *words = (int64_t *)list->data;
        for (int32_t index = 0; index < numbers; index++) {
            words[index] = (int64_t)values[index] * 2 + 1;
        }
        free(values);
        return list;
    }
#endif
    FILE *file = fopen(path->bytes, "rb");
    // How many bytes to read: all of the file, or a zone's in Android's.
    size_t limit = (size_t)-1;
#ifdef __ANDROID__
    const char *zones = "/usr/share/zoneinfo/";
    if (file == NULL && strncmp(path->bytes, zones, strlen(zones)) == 0) {
        file = android_zone_file(path->bytes + strlen(zones), &limit);
    }
#endif
    if (file == NULL) {
        int problem = errno;
#ifdef __ANDROID__
        if (strncmp(path->bytes, zones, strlen(zones)) == 0) {
            problem = ENOENT;
        }
#endif
#ifdef DESTRIER_WINDOWS
        const char *database = "/usr/share/zoneinfo/";
        if (strncmp(path->bytes, database, strlen(database)) == 0) {
            ZoneData zone = {0};
            zone.offsets = allocate_bytes(sizeof(int64_t));
            if (icu_zone(path->bytes + strlen(database), &zone)) {
                return zone_list(&zone, info);
            }
            free(zone.moments);
            free(zone.offsets);
            struct stat folder;
            if (icu_missing != NULL && stat("/usr/share/zoneinfo", &folder) != 0) {
                *error = string_from_c(icu_missing);
                return NULL;
            }
        }
#endif
        *error = string_from_c(strerror(problem));
        return NULL;
    }
    size_t capacity = 4096, length = 0, read;
    unsigned char *bytes = allocate_bytes(capacity);
    while (length < limit &&
           (read = fread(bytes + length, 1,
                         capacity - length < limit - length ? capacity - length : limit - length,
                         file)) > 0) {
        length += read;
        if (length == capacity) {
            capacity *= 2;
            bytes = realloc(bytes, capacity);
            if (bytes == NULL) {
                out_of_memory();
            }
        }
    }
    fclose(file);
    ZoneData zone = {0};
    zone.offsets = allocate_bytes(sizeof(int64_t));
    const char *problem = NULL;
    const unsigned char *data = bytes;
    size_t left = length;
    int time_size = 4;
    for (int pass = 0; pass < 2; pass++) {
        if (left < 44 || memcmp(data, "TZif", 4) != 0) {
            problem = "not a time zone file";
            break;
        }
        int version = data[4];
        int64_t counts[6];
        for (int index = 0; index < 6; index++) {
            counts[index] = big_endian(data + 20 + index * 4, 4);
        }
        // isutcnt, isstdcnt, leapcnt, timecnt, typecnt, charcnt
        int64_t transitions = counts[3], types = counts[4];
        size_t block = (size_t)(transitions * time_size + transitions + types * 6 + counts[5] +
                                counts[2] * (time_size + 4) + counts[1] + counts[0]);
        if (types < 1 || left < 44 + block) {
            problem = "a damaged time zone file";
            break;
        }
        if (pass == 0 && version >= '2') {
            // Skip the 32-bit block: the 64-bit one follows.
            data += 44 + block;
            left -= 44 + block;
            time_size = 8;
            continue;
        }
        const unsigned char *moments = data + 44;
        const unsigned char *indices = moments + transitions * time_size;
        const unsigned char *kinds = indices + transitions;
        // Before the first transition: the first type that is not daylight
        // time, as the TZif format says.
        int64_t first = 0;
        for (int64_t index = 0; index < types; index++) {
            if (kinds[index * 6 + 4] == 0) {
                first = index;
                break;
            }
        }
        zone.offsets[0] = big_endian(kinds + first * 6, 4);
        int64_t last = INT64_MIN;
        for (int64_t index = 0; index < transitions; index++) {
            int kind = indices[index];
            if (kind >= types) {
                problem = "a damaged time zone file";
                break;
            }
            last = big_endian(moments + index * time_size, time_size);
            zone_add(&zone, last, big_endian(kinds + kind * 6, 4));
        }
        if (problem == NULL && time_size == 8) {
            const char *after = (const char *)data + 44 + block;
            size_t rest = left - 44 - block;
            if (rest > 2 && after[0] == '\n') {
                const char *close = memchr(after + 1, '\n', rest - 1);
                if (close != NULL && close > after + 1) {
                    char *footer = allocate_bytes((size_t)(close - after));
                    memcpy(footer, after + 1, (size_t)(close - after - 1));
                    footer[close - after - 1] = '\0';
                    int64_t from = last == INT64_MIN ? days_from_civil(1970, 1, 1) : last;
                    if (!zone_footer(&zone, footer, from)) {
                        problem = "a time zone rule this library cannot read";
                    }
                    free(footer);
                }
            }
        }
        break;
    }
    free(bytes);
    if (problem != NULL) {
        free(zone.moments);
        free(zone.offsets);
        *error = string_from_c(problem);
        return NULL;
    }
    return zone_list(&zone, info);
}

// Nanoseconds since 1970-01-01T00:00:00Z, as an Int.

int64_t destrier_now(void) {
    struct timespec now;
    clock_gettime(CLOCK_REALTIME, &now);
    return destrier_int_from_i64((int64_t)now.tv_sec * 1000000000 + now.tv_nsec);
}

// Waits for `word` nanoseconds (an Int); nothing for zero or less.
void destrier_pause(int64_t word) {
    int64_t nanoseconds;
    if (is_small(word)) {
        nanoseconds = word >> 1;
    } else {
        nanoseconds = destrier_int_compare(word, 1) > 0 ? INT64_MAX : 0;
    }
    if (nanoseconds <= 0) {
        return;
    }
    // Under a limit, looks now and then whether it is over.
    while (current_limit != NULL && nanoseconds > 0) {
        int64_t part = nanoseconds < 5000000 ? nanoseconds : 5000000;
        int64_t started = now();
        struct timespec moment = {0, part};
        nanosleep(&moment, NULL);
        int64_t passed = now() - started;
        nanoseconds = passed >= nanoseconds ? 0 : nanoseconds - passed;
        destrier_limit_check();
    }
    if (nanoseconds <= 0) {
        return;
    }
    struct timespec wait = {nanoseconds / 1000000000, nanoseconds % 1000000000};
    while (nanosleep(&wait, &wait) != 0 && errno == EINTR) {
    }
}

// The name of the system's zone: TZ when set, else where /etc/localtime
// points inside the zone database, else "local" (meaning /etc/localtime).
String *destrier_local_zone(void) {
#ifdef DESTRIER_WEB
    // In a page: the browser's zone, by its name in the database.
    char name[256];
    int32_t written = destrier_web_local_zone(name, (int32_t)sizeof name - 1);
    if (written <= 0 || written >= (int32_t)sizeof name) {
        return string_from_c("UTC");
    }
    name[written] = '\0';
    return string_from_c(name);
#else
    const char *variable = getenv("TZ");
    if (variable != NULL && variable[0] != '\0') {
        return string_from_c(variable[0] == ':' ? variable + 1 : variable);
    }
#ifdef DESTRIER_WINDOWS
    // The zone Windows is set to, by its name in the zone database.
    if (icu_load()) {
        uint16_t wide[128];
        int status = 0;
        int32_t count = icu.default_zone(wide, 127, &status);
        if (status <= 0 && count > 0 && count < 128) {
            char name[128];
            for (int32_t index = 0; index < count; index++) {
                name[index] = wide[index] < 128 ? (char)wide[index] : '?';
            }
            name[count] = '\0';
            if (strcmp(name, "Etc/Unknown") != 0) {
                return string_from_c(name);
            }
        }
    }
#endif
#ifdef __ANDROID__
    // Android's zone is a system property, not a link.
    char property[PROP_VALUE_MAX] = "";
    if (__system_property_get("persist.sys.timezone", property) > 0) {
        return string_from_c(property);
    }
#endif
    char target[4096];
    ssize_t length = readlink("/etc/localtime", target, sizeof target - 1);
    if (length > 0) {
        target[length] = '\0';
        const char *found = strstr(target, "zoneinfo/");
        if (found != NULL) {
            return string_from_c(found + strlen("zoneinfo/"));
        }
    }
    return string_from_c("local");
#endif
}

// The code point of the first character of a string; -1 for "".
int64_t destrier_string_code(String *string) {
    if (string->length == 0) {
        return -1;
    }
    int64_t length;
    return decode_character(string->bytes, string->length, &length);
}

// The character with a code point (an Int); U+FFFD for one that is not a
// character.
String *destrier_string_of_code(int64_t word) {
    int64_t code = is_small(word) ? word >> 1 : -1;
    if (code < 0 || code > 0x10FFFF || (code >= 0xD800 && code < 0xE000)) {
        code = 0xFFFD;
    }
    char bytes[4];
    int64_t length = encode_character((uint32_t)code, bytes);
    return destrier_string_new(bytes, length);
}

// ----- Library: JSON -----------------------------------------------------------
//
// The json module's reader and writer are written in Destrier (library/
// json.dst); these functions do the work per character for them. A
// character is what `String.characters` gives (a byte and the continuation
// bytes after it), compared as the Destrier code compared them, so that what
// is read and written, and every message about text that is not JSON, stay
// the same.

// Where the character starting at `start` ends: an ASCII byte alone, or a
// byte with the continuation bytes after it, as `characters()` splits text.
static int64_t json_character_end(const String *text, int64_t start) {
    int64_t end = start + 1;
    if ((unsigned char)text->bytes[start] < 0x80) {
        return end;
    }
    while (end < text->length && is_continuation(text->bytes[end])) {
        end++;
    }
    return end;
}

// Whether the character [start, end) is the ASCII character `wanted`.
static inline bool json_is(const String *text, int64_t start, int64_t end, char wanted) {
    return end - start == 1 && text->bytes[start] == wanted;
}

// The character's code, as `code_of` gives it.
static int64_t json_code(const String *text, int64_t start, int64_t end) {
    int64_t length;
    return decode_character(text->bytes + start, end - start, &length);
}

// How many of the bytes from `at` are plain ASCII that JSON writes as
// themselves (no `"`, `\\` or control character), counted eight at a time:
// a multiple of eight, stopping before the word holding any other byte.
static inline int64_t json_plain_words(const char *bytes, int64_t at, int64_t length) {
    const uint64_t ones = 0x0101010101010101ULL, highs = 0x8080808080808080ULL;
    int64_t start = at;
#if defined(__SSE2__)
    // Sixteen at a time where the machine has the instructions for it
    // (long texts in request bodies): a signed comparison with 32 also
    // finds the bytes at or above 0x80.
    const __m128i quotes = _mm_set1_epi8('"'), backslashes = _mm_set1_epi8('\\'),
                  space = _mm_set1_epi8(32);
    while (at + 16 <= length) {
        __m128i block = _mm_loadu_si128((const __m128i *)(const void *)(bytes + at));
        __m128i special = _mm_or_si128(
            _mm_or_si128(_mm_cmpeq_epi8(block, quotes), _mm_cmpeq_epi8(block, backslashes)),
            _mm_cmplt_epi8(block, space));
        if (_mm_movemask_epi8(special) != 0) {
            break;
        }
        at += 16;
    }
#endif
    while (at + 8 <= length) {
        uint64_t word;
        memcpy(&word, bytes + at, 8);
        uint64_t quote = word ^ (ones * '"');
        uint64_t backslash = word ^ (ones * '\\');
        // A byte at or above 0x80, below 32, or a zero of `quote` or
        // `backslash`, sets a high bit (exactly when there is one).
        uint64_t special = (word | ((word - ones * 32) & ~word)) | ((quote - ones) & ~quote) |
                           ((backslash - ones) & ~backslash);
        if ((special & highs) != 0) {
            break;
        }
        at += 8;
    }
    return at - start;
}

// Whether JSON writes a byte of a text as an escape. Those of the characters
// past ASCII, all at or above 0x80, are written as they are.
static inline bool json_escapes(char byte) {
    return (unsigned char)byte < 32 || byte == '"' || byte == '\\';
}

// The first byte at or after `at` that `json_escapes`, or `length`.
static inline int64_t json_next_escape(const char *bytes, int64_t at, int64_t length) {
#if defined(__SSE2__)
    const __m128i quotes = _mm_set1_epi8('"'), backslashes = _mm_set1_epi8('\\'),
                  control = _mm_set1_epi8(31);
    for (; at + 16 <= length; at += 16) {
        __m128i block = _mm_loadu_si128((const __m128i *)(const void *)(bytes + at));
        // As unsigned bytes, those up to 31 are their own minimum with it.
        __m128i found = _mm_or_si128(
            _mm_or_si128(_mm_cmpeq_epi8(block, quotes), _mm_cmpeq_epi8(block, backslashes)),
            _mm_cmpeq_epi8(_mm_min_epu8(block, control), block));
        int mask = _mm_movemask_epi8(found);
        if (mask != 0) {
            return at + __builtin_ctz((unsigned)mask);
        }
    }
#else
    const uint64_t ones = 0x0101010101010101ULL, highs = 0x8080808080808080ULL;
    for (; at + 8 <= length; at += 8) {
        uint64_t word;
        memcpy(&word, bytes + at, 8);
        uint64_t quote = word ^ (ones * '"');
        uint64_t backslash = word ^ (ones * '\\');
        // A zero of `quote` or `backslash`, or a byte below 32, sets a high
        // bit (exactly when there is one).
        uint64_t found = ((word - ones * 32) & ~word) | ((quote - ones) & ~quote) |
                         ((backslash - ones) & ~backslash);
        if ((found & highs) != 0) {
            break;
        }
    }
#endif
    while (at < length && !json_escapes(bytes[at])) {
        at++;
    }
    return at;
}

// Writes the quoted text to `out` when it is not NULL; returns its length.
static int64_t json_quote_into(const String *text, char *out) {
    static const char hex[] = "0123456789abcdef";
    int64_t written = 1;
    if (out != NULL) {
        out[0] = '"';
    }
    int64_t index = 0;
    for (;;) {
        int64_t next = json_next_escape(text->bytes, index, text->length);
        if (out != NULL) {
            memcpy(out + written, text->bytes + index, (size_t)(next - index));
        }
        written += next - index;
        if (next == text->length) {
            break;
        }
        unsigned char byte = (unsigned char)text->bytes[next];
        char escape[6] = {'\\', 0, 0, 0, 0, 0};
        int64_t length = 2;
        if (byte == '"' || byte == '\\') {
            escape[1] = (char)byte;
        } else if (byte == '\n') {
            escape[1] = 'n';
        } else if (byte == '\t') {
            escape[1] = 't';
        } else {
            memcpy(escape, "\\u00", 4);
            escape[4] = byte < 16 ? '0' : '1';
            escape[5] = hex[byte % 16];
            length = 6;
        }
        if (out != NULL) {
            memcpy(out + written, escape, (size_t)length);
        }
        written += length;
        index = next + 1;
    }
    if (out != NULL) {
        out[written] = '"';
    }
    return written + 1;
}

// The text in quotes with `"`, `\`, line breaks, tabs and other control
// characters escaped, as JSON writes a string.
String *destrier_json_quoted(String *text) {
    int64_t length = json_quote_into(text, NULL);
    String *result = destrier_allocate((int64_t)sizeof(String) + length + 1, NULL);
    result->length = length;
    json_quote_into(text, result->bytes);
    result->bytes[length] = '\0';
    return result;
}

// `out` (owned) followed by `text` in quotes, as `destrier_json_quoted`
// writes it: added to `out` in place when nothing else holds it, as
// `destrier_string_append_all` does.
String *destrier_json_quoted_onto(String *out, String *text) {
    int64_t length = json_quote_into(text, NULL);
    int64_t total = out->length + length;
    size_t needed = sizeof(String) + (size_t)total + 1;
    String *result = out;
    if (atomic_load_explicit(&out->header.count, memory_order_acquire) != 1) {
        result = destrier_allocate((int64_t)needed, NULL);
        memcpy(result->bytes, out->bytes, (size_t)out->length);
        result->length = out->length;
        destrier_release(out);
    } else if (object_room(out) < needed) {
        result = object_resize(out, needed + needed / 2);
    }
    json_quote_into(text, result->bytes + result->length);
    result->length = total;
    result->bytes[total] = '\0';
    return result;
}

// Splitting JSON text into tokens, for the reader: `{`, `}`, `[`, `]`, `:`,
// `,`, `true`, `false`, `null`, a number's text (checked against JSON's
// grammar), or `"` followed by a string's decoded text. Text that cannot
// start a token ends the list with a last token: `!` followed by the
// message for a string that cannot be read, or `?` for anything else (the
// reader then says what it expected there).
#define JSON_SEEN 512
#define JSON_SEEN_LENGTH 32

typedef struct JsonScan {
    const String *text;
    int64_t at;         // byte offset
    int64_t character;  // characters before `at`
    Pieces pieces;
    const TypeInfo *info;
    int64_t count;  // tokens added
    // When only looking for where the token at `wanted` starts (`info` is
    // NULL): its character offset, once found.
    int64_t wanted;
    int64_t found;
    char *buffer;
    int64_t buffer_length;
    int64_t buffer_capacity;
    // Short strings already made, shared by later tokens with the same
    // text: the keys of objects repeat, often their values too.
    String *seen[JSON_SEEN];
} JsonScan;

static void json_add(JsonScan *scan, const char *bytes, int64_t length, int64_t character) {
    if (scan->count == scan->wanted) {
        scan->found = character;
    }
    scan->count++;
    if (scan->info == NULL) {
        return;
    }
    if (length <= 1 || length > JSON_SEEN_LENGTH) {
        pieces_add(&scan->pieces, scan->info, bytes, length);
        return;
    }
    // FNV-1a.
    uint64_t hash = 14695981039346656037ULL;
    for (int64_t index = 0; index < length; index++) {
        hash = (hash ^ (unsigned char)bytes[index]) * 1099511628211ULL;
    }
    String **slot = &scan->seen[hash % JSON_SEEN];
    String *seen = *slot;
    if (seen == NULL || seen->length != length || memcmp(seen->bytes, bytes, (size_t)length) != 0) {
        if (seen != NULL) {
            destrier_release(seen);
        }
        seen = destrier_string_new(bytes, length);
        *slot = seen;
    }
    destrier_retain(seen);
    pieces_add_string(&scan->pieces, scan->info, seen);
}

static void json_scan_done(JsonScan *scan) {
    free(scan->buffer);
    for (int index = 0; index < JSON_SEEN; index++) {
        if (scan->seen[index] != NULL) {
            destrier_release(scan->seen[index]);
        }
    }
}

// Advances one character.
static void json_step(JsonScan *scan) {
    scan->at = json_character_end(scan->text, scan->at);
    scan->character++;
}

static bool json_space(const JsonScan *scan, int64_t start, int64_t end) {
    return json_is(scan->text, start, end, ' ') || json_is(scan->text, start, end, '\n') ||
           json_is(scan->text, start, end, '\t') || json_code(scan->text, start, end) == 13;
}

static void json_buffer_add(JsonScan *scan, const char *bytes, int64_t length) {
    if (scan->buffer_length + length > scan->buffer_capacity) {
        int64_t capacity = scan->buffer_capacity == 0 ? 64 : scan->buffer_capacity * 2;
        while (capacity < scan->buffer_length + length) {
            capacity *= 2;
        }
        scan->buffer = realloc(scan->buffer, (size_t)capacity);
        if (scan->buffer == NULL) {
            out_of_memory();
        }
        scan->buffer_capacity = capacity;
    }
    memcpy(scan->buffer + scan->buffer_length, bytes, (size_t)length);
    scan->buffer_length += length;
}

// Adds the failure `!` token with its message: `prefix`, then the
// character at the scan's position in backquotes (or "the end of the
// text"), then `suffix` and the position, as `failure` in json.dst writes
// it. Without `with_character`, only `prefix` and the position.
static void json_failure(JsonScan *scan, int64_t token_start, const char *prefix,
                         bool with_character) {
    int64_t at = scan->at;
    const char *found = "";
    int64_t found_length = 0;
    const char *quote = "";
    if (with_character) {
        if (at >= scan->text->length) {
            found = "the end of the text";
            found_length = (int64_t)strlen(found);
        } else {
            found = scan->text->bytes + at;
            found_length = json_character_end(scan->text, at) - at;
            quote = "`";
        }
    }
    const char *between = with_character ? " at character " : "";
    char number[24];
    snprintf(number, sizeof number, "%" PRId64, scan->character + 1);
    int64_t length = (int64_t)(strlen(prefix) + 2 * strlen(quote) + strlen(between) +
                               strlen(number)) +
                     found_length;
    char *message = allocate_bytes((size_t)length + 1);
    snprintf(message, (size_t)length + 1, "%s%s%.*s%s%s%s", prefix, quote, (int)found_length,
             found, quote, between, number);
    json_add(scan, "!", 1, token_start);
    json_add(scan, message, length, token_start);
    free(message);
}

// The failure `failure` in json.dst makes for the scan's position.
static void json_fail(JsonScan *scan, int64_t token_start, const char *expected) {
    char prefix[64];
    snprintf(prefix, sizeof prefix, "expected %s, found ", expected);
    json_failure(scan, token_start, prefix, true);
}

// Reads four hexadecimal digits at the scan's position; -1 when there are
// not four.
static int64_t json_hexadecimal(JsonScan *scan) {
    int64_t value = 0;
    int64_t at = scan->at;
    for (int count = 0; count < 4; count++) {
        if (at >= scan->text->length) {
            return -1;
        }
        int64_t end = json_character_end(scan->text, at);
        if (end - at != 1) {
            return -1;
        }
        char digit = scan->text->bytes[at];
        int64_t number = digit >= '0' && digit <= '9'   ? digit - '0'
                         : digit >= 'a' && digit <= 'f' ? digit - 'a' + 10
                         : digit >= 'A' && digit <= 'F' ? digit - 'A' + 10
                                                        : -1;
        if (number < 0) {
            return -1;
        }
        value = value * 16 + number;
        at = end;
    }
    return value;
}

// Moves `count` characters ahead.
static void json_skip(JsonScan *scan, int count) {
    for (int index = 0; index < count && scan->at < scan->text->length; index++) {
        json_step(scan);
    }
}

// A string, from its opening quote. False when it cannot be read: the
// failure was added.
static bool json_string(JsonScan *scan) {
    const String *text = scan->text;
    int64_t token_start = scan->character;
    json_step(scan);
    scan->buffer_length = 0;
    for (;;) {
        // A run of characters that stand for themselves.
        int64_t run = scan->at;
        int64_t characters = json_plain_words(text->bytes, scan->at, text->length);
        scan->at += characters;
        while (scan->at < text->length) {
            unsigned char byte = (unsigned char)text->bytes[scan->at];
            if (byte >= 32 && byte < 0x80 && byte != '"' && byte != '\\') {
                scan->at++;
                characters++;
                continue;
            }
            int64_t end = json_character_end(text, scan->at);
            if (json_is(text, scan->at, end, '"') || json_is(text, scan->at, end, '\\') ||
                json_code(text, scan->at, end) < 32) {
                break;
            }
            scan->at = end;
            characters++;
        }
        json_buffer_add(scan, text->bytes + run, scan->at - run);
        scan->character += characters;
        if (scan->at >= text->length) {
            json_fail(scan, token_start, "a closing `\"`");
            return false;
        }
        int64_t end = json_character_end(text, scan->at);
        if (json_is(text, scan->at, end, '"')) {
            json_step(scan);
            json_add(scan, "\"", 1, token_start);
            json_add(scan, scan->buffer, scan->buffer_length, token_start);
            return true;
        }
        if (!json_is(text, scan->at, end, '\\')) {
            // A control character.
            json_failure(scan, token_start,
                         "a line break or control character inside a string, at character ",
                         false);
            return false;
        }
        json_step(scan);
        if (scan->at >= text->length) {
            json_fail(scan, token_start, "an escape");
            return false;
        }
        end = json_character_end(text, scan->at);
        const char *simple = NULL;
        if (end - scan->at == 1) {
            switch (text->bytes[scan->at]) {
            case '"': simple = "\""; break;
            case '\\': simple = "\\"; break;
            case '/': simple = "/"; break;
            case 'n': simple = "\n"; break;
            case 't': simple = "\t"; break;
            case 'b': simple = "\b"; break;
            case 'f': simple = "\f"; break;
            case 'r': simple = "\r"; break;
            default: break;
            }
        }
        if (simple != NULL) {
            json_buffer_add(scan, simple, 1);
            json_step(scan);
            continue;
        }
        if (!json_is(text, scan->at, end, 'u')) {
            json_fail(scan, token_start, "an escape like \\n or \\u00e9");
            return false;
        }
        json_step(scan);
        int64_t code = json_hexadecimal(scan);
        if (code < 0) {
            json_fail(scan, token_start, "four hexadecimal digits");
            return false;
        }
        json_skip(scan, 4);
        if (code >= 0xD800 && code < 0xDC00 && scan->at < text->length &&
            json_is(text, scan->at, json_character_end(text, scan->at), '\\')) {
            int64_t backslash = scan->at;
            int64_t backslash_character = scan->character;
            json_step(scan);
            if (scan->at < text->length &&
                json_is(text, scan->at, json_character_end(text, scan->at), 'u')) {
                json_step(scan);
                int64_t low = json_hexadecimal(scan);
                if (low < 0) {
                    json_fail(scan, token_start, "four hexadecimal digits");
                    return false;
                }
                if (low >= 0xDC00 && low < 0xE000) {
                    json_skip(scan, 4);
                    code = 0x10000 + (code - 0xD800) * 1024 + (low - 0xDC00);
                    char bytes[4];
                    json_buffer_add(scan, bytes, encode_character((uint32_t)code, bytes));
                    continue;
                }
            }
            // Not a pair: the lone half stands alone, the escape after it
            // is read next.
            scan->at = backslash;
            scan->character = backslash_character;
        }
        if (code >= 0xD800 && code < 0xE000) {
            code = 0xFFFD;
        }
        char bytes[4];
        json_buffer_add(scan, bytes, encode_character((uint32_t)code, bytes));
    }
}

static bool json_number_character(char byte) {
    return (byte >= '0' && byte <= '9') || byte == '+' || byte == '-' || byte == '.' ||
           byte == 'e' || byte == 'E';
}

static bool json_digits(const char *bytes, int64_t length) {
    if (length == 0) {
        return false;
    }
    for (int64_t index = 0; index < length; index++) {
        if (bytes[index] < '0' || bytes[index] > '9') {
            return false;
        }
    }
    return true;
}

// JSON's number grammar: -?(0|[1-9][0-9]*)(\.[0-9]+)?([eE][+-]?[0-9]+)?
static bool json_number_text(const char *bytes, int64_t length) {
    if (length > 0 && bytes[0] == '-') {
        bytes++;
        length--;
    }
    int64_t exponent = 0;
    while (exponent < length && bytes[exponent] != 'e' && bytes[exponent] != 'E') {
        exponent++;
    }
    int64_t point = 0;
    while (point < exponent && bytes[point] != '.') {
        point++;
    }
    const char *integer = bytes;
    int64_t integer_length = point;
    if (!json_digits(integer, integer_length) || (integer[0] == '0' && integer_length > 1)) {
        return false;
    }
    if (point < exponent && !json_digits(bytes + point + 1, exponent - point - 1)) {
        return false;
    }
    if (exponent < length) {
        const char *digits = bytes + exponent + 1;
        int64_t count = length - exponent - 1;
        if (count > 0 && (digits[0] == '+' || digits[0] == '-')) {
            digits++;
            count--;
        }
        if (!json_digits(digits, count)) {
            return false;
        }
    }
    return true;
}

// Scans the text; stops early once the token `scan->wanted` is found when
// only counting.
static void json_scan(JsonScan *scan) {
    const String *text = scan->text;
    while (scan->at < text->length) {
        if (scan->info == NULL && scan->found >= 0) {
            return;
        }
        int64_t end = json_character_end(text, scan->at);
        if (json_space(scan, scan->at, end)) {
            scan->at = end;
            scan->character++;
            continue;
        }
        int64_t start = scan->at;
        int64_t token_start = scan->character;
        char first = end - start == 1 ? text->bytes[start] : 0;
        switch (first) {
        case '{':
        case '}':
        case '[':
        case ']':
        case ':':
        case ',':
            json_add(scan, text->bytes + start, 1, token_start);
            json_step(scan);
            continue;
        case '"':
            if (!json_string(scan)) {
                return;
            }
            continue;
        case 't':
        case 'f':
        case 'n': {
            const char *word = first == 't' ? "true" : first == 'f' ? "false" : "null";
            int64_t length = (int64_t)strlen(word);
            // Its characters must be the word's, one byte each.
            int64_t at = start;
            int64_t count = 0;
            while (count < length && at < text->length) {
                int64_t next = json_character_end(text, at);
                if (next - at != 1 || text->bytes[at] != word[count]) {
                    break;
                }
                at = next;
                count++;
            }
            if (count < length) {
                json_add(scan, "?", 1, token_start);
                return;
            }
            json_add(scan, word, length, token_start);
            scan->at = at;
            scan->character += length;
            continue;
        }
        default: {
            int64_t at = start;
            int64_t count = 0;
            while (at < text->length) {
                int64_t next = json_character_end(text, at);
                if (next - at != 1 || !json_number_character(text->bytes[at])) {
                    break;
                }
                at = next;
                count++;
            }
            if (!json_number_text(text->bytes + start, at - start)) {
                json_add(scan, "?", 1, token_start);
                return;
            }
            json_add(scan, text->bytes + start, at - start, token_start);
            scan->at = at;
            scan->character += count;
            continue;
        }
        }
    }
}

List *destrier_json_tokens(String *text, const TypeInfo *info) {
    JsonScan scan = {.text = text, .info = info, .wanted = -1, .found = -1};
    json_scan(&scan);
    json_scan_done(&scan);
    return pieces_finish(&scan.pieces, info);
}

// The character offset where the token at `index` of `destrier_json_tokens`
// starts; past the last token, the length of the text in characters.
int64_t destrier_json_token_position(String *text, int64_t index_word) {
    int64_t index = is_small(index_word) ? small_value(index_word) : INT64_MAX;
    JsonScan scan = {.text = text, .info = NULL, .wanted = index, .found = -1};
    json_scan(&scan);
    json_scan_done(&scan);
    if (scan.found >= 0) {
        return scan.found;
    }
    // Characters as `String.characters` counts them.
    int64_t count = 0;
    for (int64_t at = 0; at < text->length; at = json_character_end(text, at)) {
        count++;
    }
    return count;
}

// ----- Json values made natively ----------------------------------------------
//
// `parse(text)` of the json module builds its `Json` value here, in one pass
// over the text, without the token list and the reader in Destrier: each
// value is made by `make` (a Destrier function of json.dst, called through
// its adapter) and each object field by `field`, so that this code needs to
// know nothing of how an enum value is laid out, only its size (from its
// type information). Anything that is not plain, well-formed JSON (or that
// nests very deep) gives up: the result is then empty, and json.dst reads
// the text again the slow way, which finds the problem and words the
// message.

typedef void (*Adapter5)(Closure *function, void *first, void *second, void *third, void *fourth,
                         void *fifth, void *result);

#define JSON_BUILD_DEPTH 400

typedef struct JsonBuild {
    const char *bytes;
    int64_t length;
    int64_t at;
    Closure *make;
    Adapter5 make_adapter;
    Closure *field;
    Adapter2 field_adapter;
    const TypeInfo *json;   // a `Json` value
    const TypeInfo *pair;   // a `Pair<String, Json>`
    String *no_text;
    List *no_items;
    List *no_fields;
    char *buffer;
    int64_t buffer_length;
    int64_t buffer_capacity;
    // Values being gathered for the arrays and objects open around the
    // current one: one stack for all of them, each container starting
    // where its first value went.
    char *stack;
    int64_t stack_length;  // bytes
    int64_t stack_capacity;
    String *seen[JSON_SEEN];
    int depth;
} JsonBuild;

static inline void json_build_space(JsonBuild *build) {
    while (build->at < build->length) {
        char byte = build->bytes[build->at];
        if (byte != ' ' && byte != '\n' && byte != '\t' && byte != '\r') {
            return;
        }
        build->at++;
    }
}

static void json_build_buffer(JsonBuild *build, const char *bytes, int64_t length) {
    if (build->buffer_length + length > build->buffer_capacity) {
        int64_t capacity = build->buffer_capacity == 0 ? 64 : build->buffer_capacity * 2;
        while (capacity < build->buffer_length + length) {
            capacity *= 2;
        }
        build->buffer = realloc(build->buffer, (size_t)capacity);
        if (build->buffer == NULL) {
            out_of_memory();
        }
        build->buffer_capacity = capacity;
    }
    memcpy(build->buffer + build->buffer_length, bytes, (size_t)length);
    build->buffer_length += length;
}

// Room for `size` more bytes on the stack of gathered values.
static char *json_build_push(JsonBuild *build, int64_t size) {
    if (build->stack_length + size > build->stack_capacity) {
        int64_t capacity = build->stack_capacity == 0 ? 1024 : build->stack_capacity * 2;
        while (capacity < build->stack_length + size) {
            capacity *= 2;
        }
        build->stack = realloc(build->stack, (size_t)capacity);
        if (build->stack == NULL) {
            out_of_memory();
        }
        build->stack_capacity = capacity;
    }
    char *slot = build->stack + build->stack_length;
    build->stack_length += size;
    return slot;
}

// Releases the gathered values from `start` on (when giving up).
static void json_build_drop(JsonBuild *build, int64_t start, const TypeInfo *info) {
    for (int64_t at = start; at < build->stack_length; at += info->size) {
        info->release(build->stack + at);
    }
    build->stack_length = start;
}

// A string's text as a String, short ones shared as `json_add` does.
static String *json_build_text(JsonBuild *build, const char *bytes, int64_t length) {
    if (length == 1 && (unsigned char)bytes[0] < 0x80) {
        return (String *)&ascii_strings[(unsigned char)bytes[0]];
    }
    if (length == 0 || length > JSON_SEEN_LENGTH) {
        return destrier_string_new(bytes, length);
    }
    uint64_t hash = 14695981039346656037ULL;
    for (int64_t index = 0; index < length; index++) {
        hash = (hash ^ (unsigned char)bytes[index]) * 1099511628211ULL;
    }
    String **slot = &build->seen[hash % JSON_SEEN];
    String *seen = *slot;
    if (seen == NULL || seen->length != length || memcmp(seen->bytes, bytes, (size_t)length) != 0) {
        if (seen != NULL) {
            destrier_release(seen);
        }
        seen = destrier_string_new(bytes, length);
        *slot = seen;
    }
    destrier_retain(seen);
    return seen;
}

static int64_t json_build_hexadecimal(JsonBuild *build) {
    if (build->at + 4 > build->length) {
        return -1;
    }
    int64_t value = 0;
    for (int count = 0; count < 4; count++) {
        char digit = build->bytes[build->at + count];
        int64_t number = digit >= '0' && digit <= '9'   ? digit - '0'
                         : digit >= 'a' && digit <= 'f' ? digit - 'a' + 10
                         : digit >= 'A' && digit <= 'F' ? digit - 'A' + 10
                                                        : -1;
        if (number < 0) {
            return -1;
        }
        value = value * 16 + number;
    }
    build->at += 4;
    return value;
}

// A string from its opening quote, as `json_string` reads it; NULL when it
// cannot be read.
static String *json_build_string(JsonBuild *build) {
    const char *bytes = build->bytes;
    build->at++;
    int64_t run = build->at;
    build->at += json_plain_words(bytes, build->at, build->length);
    // The common case: no escape, the text is the bytes between quotes.
    bool escaped = false;
    build->buffer_length = 0;
    for (;;) {
        while (build->at < build->length) {
            unsigned char byte = (unsigned char)bytes[build->at];
            if (byte >= 32 && byte < 0x80 && byte != '"' && byte != '\\') {
                build->at++;
                continue;
            }
            if (byte < 0x80) {
                break;
            }
            int64_t end = build->at + 1;
            while (end < build->length && is_continuation(bytes[end])) {
                end++;
            }
            int64_t used;
            if (decode_character(bytes + build->at, end - build->at, &used) < 32) {
                return NULL;
            }
            build->at = end + json_plain_words(bytes, end, build->length);
        }
        if (build->at >= build->length) {
            return NULL;
        }
        char byte = bytes[build->at];
        if (byte == '"') {
            String *text;
            if (!escaped) {
                text = json_build_text(build, bytes + run, build->at - run);
            } else {
                json_build_buffer(build, bytes + run, build->at - run);
                text = json_build_text(build, build->buffer, build->buffer_length);
            }
            build->at++;
            return text;
        }
        if (byte != '\\') {
            return NULL;  // a control character
        }
        escaped = true;
        json_build_buffer(build, bytes + run, build->at - run);
        build->at++;
        if (build->at >= build->length) {
            return NULL;
        }
        char simple = 0;
        switch (bytes[build->at]) {
        case '"': simple = '"'; break;
        case '\\': simple = '\\'; break;
        case '/': simple = '/'; break;
        case 'n': simple = '\n'; break;
        case 't': simple = '\t'; break;
        case 'b': simple = '\b'; break;
        case 'f': simple = '\f'; break;
        case 'r': simple = '\r'; break;
        case 'u': break;
        default: return NULL;
        }
        build->at++;
        if (simple != 0) {
            json_build_buffer(build, &simple, 1);
            run = build->at;
            continue;
        }
        int64_t code = json_build_hexadecimal(build);
        if (code < 0) {
            return NULL;
        }
        if (code >= 0xD800 && code < 0xDC00 && build->at + 1 < build->length &&
            bytes[build->at] == '\\' && bytes[build->at + 1] == 'u') {
            int64_t backslash = build->at;
            build->at += 2;
            int64_t low = json_build_hexadecimal(build);
            if (low < 0) {
                return NULL;
            }
            if (low >= 0xDC00 && low < 0xE000) {
                code = 0x10000 + (code - 0xD800) * 1024 + (low - 0xDC00);
            } else {
                // Not a pair: the lone half stands alone, the escape after
                // it is read next.
                build->at = backslash;
            }
        }
        if (code >= 0xD800 && code < 0xE000) {
            code = 0xFFFD;
        }
        char encoded[4];
        json_build_buffer(build, encoded, encode_character((uint32_t)code, encoded));
        run = build->at;
    }
}

// Powers of ten a double holds exactly.
static const double json_exact_tens[] = {1e0,  1e1,  1e2,  1e3,  1e4,  1e5,  1e6,  1e7,
                                         1e8,  1e9,  1e10, 1e11, 1e12, 1e13, 1e14, 1e15,
                                         1e16, 1e17, 1e18, 1e19, 1e20, 1e21, 1e22};

// A number, checked against JSON's grammar and read as `to_float` reads it;
// false when it is not one.
static bool json_build_number(JsonBuild *build, double *out) {
    const char *bytes = build->bytes;
    int64_t start = build->at;
    int64_t at = start;
    while (at < build->length && json_number_character(bytes[at])) {
        at++;
    }
    if (!json_number_text(bytes + start, at - start)) {
        return false;
    }
    build->at = at;
    // Up to 15 significant digits and a small power of ten: one exact
    // integer and one correctly rounded multiplication or division give
    // the closest double, as strtod does.
    int64_t index = start;
    bool negative = bytes[index] == '-';
    if (negative) {
        index++;
    }
    uint64_t mantissa = 0;
    int digits = 0;
    int64_t scale = 0;
    bool simple = true;
    for (; index < at && bytes[index] >= '0' && bytes[index] <= '9'; index++) {
        mantissa = mantissa * 10 + (uint64_t)(bytes[index] - '0');
        digits += mantissa != 0;
    }
    if (index < at && bytes[index] == '.') {
        for (index++; index < at && bytes[index] >= '0' && bytes[index] <= '9'; index++) {
            mantissa = mantissa * 10 + (uint64_t)(bytes[index] - '0');
            digits += mantissa != 0;
            scale--;
        }
    }
    if (index < at) {
        simple = false;  // an exponent: left to strtod
    }
    if (simple && digits <= 15 && scale >= -22) {
        double value = (double)mantissa;
        value = scale < 0 ? value / json_exact_tens[-scale] : value;
        *out = negative ? -value : value;
        return true;
    }
    char small[64];
    char *text = at - start < (int64_t)sizeof small ? small : allocate_bytes((size_t)(at - start) + 1);
    memcpy(text, bytes + start, (size_t)(at - start));
    text[at - start] = '\0';
    char *end = NULL;
    errno = 0;
    // Past a Float's range it reads as infinity (how `to_json` writes
    // one: 1e999), and below it as 0 or the nearest tiny number, as
    // JavaScript's and Python's JSON readers do.
    double value = strtod(text, &end);
    bool read = end == text + (at - start);
    if (text != small) {
        free(text);
    }
    *out = value;
    return read;
}

// Makes a value with `make`: kind 0 null, 1 false, 2 true, 3 a number,
// 4 text, 5 an array, 6 an object. The text and lists are moved in.
static void json_build_make(JsonBuild *build, int64_t kind, double number, String *text,
                            List *items, List *fields, void *out) {
    int64_t kind_word = small_word(kind);
    if (text == NULL) {
        text = build->no_text;
        destrier_retain(text);
    }
    if (items == NULL) {
        items = build->no_items;
        destrier_retain(items);
    }
    if (fields == NULL) {
        fields = build->no_fields;
        destrier_retain(fields);
    }
    build->make_adapter(build->make, &kind_word, &number, &text, &items, &fields, out);
}

// The gathered values from `start` as a list, taken off the stack.
static List *json_build_list(JsonBuild *build, int64_t start, const TypeInfo *info) {
    int64_t bytes = build->stack_length - start;
    List *list = destrier_list_new(info, bytes / info->size);
    memcpy(list->data, build->stack + start, (size_t)bytes);
    build->stack_length = start;
    return list;
}

// Reads one value into `out`; false when the text is not plain JSON there.
static bool json_build_value(JsonBuild *build, void *out) {
    json_build_space(build);
    if (build->at >= build->length) {
        return false;
    }
    const char *bytes = build->bytes;
    char first = bytes[build->at];
    switch (first) {
    case '"': {
        String *text = json_build_string(build);
        if (text == NULL) {
            return false;
        }
        json_build_make(build, 4, 0, text, NULL, NULL, out);
        return true;
    }
    case 't':
    case 'f':
    case 'n': {
        const char *word = first == 't' ? "true" : first == 'f' ? "false" : "null";
        int64_t length = (int64_t)strlen(word);
        if (build->at + length > build->length || memcmp(bytes + build->at, word, (size_t)length) != 0) {
            return false;
        }
        build->at += length;
        json_build_make(build, first == 't' ? 2 : first == 'f' ? 1 : 0, 0, NULL, NULL, NULL, out);
        return true;
    }
    case '[': {
        if (++build->depth > JSON_BUILD_DEPTH) {
            return false;
        }
        build->at++;
        int64_t start = build->stack_length;
        json_build_space(build);
        if (build->at < build->length && bytes[build->at] == ']') {
            build->at++;
        } else {
            for (;;) {
                _Alignas(16) char value[64];
                if (!json_build_value(build, value)) {
                    json_build_drop(build, start, build->json);
                    return false;
                }
                memcpy(json_build_push(build, build->json->size), value, (size_t)build->json->size);
                json_build_space(build);
                char next = build->at < build->length ? bytes[build->at] : 0;
                build->at++;
                if (next == ']') {
                    break;
                }
                if (next != ',') {
                    json_build_drop(build, start, build->json);
                    return false;
                }
            }
        }
        build->depth--;
        List *items = json_build_list(build, start, build->json);
        json_build_make(build, 5, 0, NULL, items, NULL, out);
        return true;
    }
    case '{': {
        if (++build->depth > JSON_BUILD_DEPTH) {
            return false;
        }
        build->at++;
        int64_t start = build->stack_length;
        json_build_space(build);
        if (build->at < build->length && bytes[build->at] == '}') {
            build->at++;
        } else {
            for (;;) {
                json_build_space(build);
                String *key = build->at < build->length && bytes[build->at] == '"'
                                  ? json_build_string(build)
                                  : NULL;
                if (key == NULL) {
                    json_build_drop(build, start, build->pair);
                    return false;
                }
                json_build_space(build);
                _Alignas(16) char value[64];
                if (build->at >= build->length || bytes[build->at] != ':' ||
                    (build->at++, !json_build_value(build, value))) {
                    destrier_release(key);
                    json_build_drop(build, start, build->pair);
                    return false;
                }
                _Alignas(16) char pair[64];
                build->field_adapter(build->field, &key, value, pair);
                memcpy(json_build_push(build, build->pair->size), pair, (size_t)build->pair->size);
                json_build_space(build);
                char next = build->at < build->length ? bytes[build->at] : 0;
                build->at++;
                if (next == '}') {
                    break;
                }
                if (next != ',') {
                    json_build_drop(build, start, build->pair);
                    return false;
                }
            }
        }
        build->depth--;
        List *fields = json_build_list(build, start, build->pair);
        json_build_make(build, 6, 0, NULL, NULL, fields, out);
        return true;
    }
    default: {
        double number;
        if (!json_build_number(build, &number)) {
            return false;
        }
        json_build_make(build, 3, number, NULL, NULL, NULL, out);
        return true;
    }
    }
}

// The `Json` value of the whole text as a list of one value; an empty list
// when the text is not plain JSON (json.dst then reads it the slow way).
List *destrier_json_build(String *text, Closure *make, void *make_adapter, Closure *field,
                          void *field_adapter, const TypeInfo *json, const TypeInfo *pair) {
    JsonBuild build = {
        .bytes = text->bytes,
        .length = text->length,
        .make = make,
        .make_adapter = (Adapter5)make_adapter,
        .field = field,
        .field_adapter = (Adapter2)field_adapter,
        .json = json,
        .pair = pair,
    };
    if (json->size > 64 || pair->size > 64) {
        return destrier_list_new(json, 0);
    }
    build.no_text = destrier_string_new("", 0);
    build.no_items = destrier_list_new(json, 0);
    build.no_fields = destrier_list_new(pair, 0);
    _Alignas(16) char value[64];
    bool read = json_build_value(&build, value);
    if (read) {
        json_build_space(&build);
        if (build.at < build.length) {
            json->release(value);
            read = false;
        }
    }
    free(build.buffer);
    free(build.stack);
    for (int index = 0; index < JSON_SEEN; index++) {
        if (build.seen[index] != NULL) {
            destrier_release(build.seen[index]);
        }
    }
    destrier_release(build.no_text);
    destrier_release(build.no_items);
    destrier_release(build.no_fields);
    List *result = destrier_list_new(json, read ? 1 : 0);
    if (read) {
        memcpy(result->data, value, (size_t)json->size);
    }
    return result;
}

// ----- Values read from JSON directly --------------------------------------
//
// `parse<T>(text)` first tries to build the program's own value here, in
// one pass over the text, from a plan the compiler writes for `T`
// (src/codegen/json_plan.rs): no `Json` value is made, read and dropped.
// It takes only what the generated reader would read without a problem,
// with the same values (the same string, number and grammar rules as
// `json_build` above): anything else (a value of another kind, a field
// missing, a key given twice, text that is not plain JSON) gives up, and
// the generated reader reads the text again and words the message.

enum {
    PLAN_INT = 1,
    PLAN_FLOAT = 2,
    PLAN_BOOL = 3,
    PLAN_STRING = 4,
    PLAN_LIST = 5,
    PLAN_OPTIONAL = 6,
    PLAN_CLASS = 7,
};

typedef struct JsonPlan JsonPlan;

typedef struct JsonPlanField {
    const char *name;  // not ended by a zero byte
    int64_t length;
    int64_t offset;    // in the object
    const JsonPlan *plan;
    int64_t missing;   // 1: left out of the text, the field is `none`
} JsonPlanField;

struct JsonPlan {
    int64_t kind;
    int64_t size;            // of the value; of the object for a class
    const TypeInfo *info;    // of the value
    const JsonPlan *inner;   // a list's items, an optional's value
    int64_t offset;          // of an optional's value
    void (*drop)(Object *);  // a class's
    int64_t count;           // a class's fields
    const JsonPlanField *fields;
    int64_t spare;
};

#define JSON_SLOT 64

// Releases the gathered items from `start` on: Floats and Bools own
// nothing and have no `release`.
static void json_decode_drop(JsonBuild *build, int64_t start, const TypeInfo *info) {
    if (info->release == NULL) {
        build->stack_length = start;
        return;
    }
    json_build_drop(build, start, info);
}

static bool json_decode_value(JsonBuild *build, const JsonPlan *plan, void *out);

// Checks and passes over one value of any kind (an object's key the class
// does not have).
static bool json_skip_value(JsonBuild *build) {
    json_build_space(build);
    if (build->at >= build->length) {
        return false;
    }
    const char *bytes = build->bytes;
    char first = bytes[build->at];
    switch (first) {
    case '"': {
        String *text = json_build_string(build);
        if (text == NULL) {
            return false;
        }
        destrier_release(text);
        return true;
    }
    case 't':
    case 'f':
    case 'n': {
        const char *word = first == 't' ? "true" : first == 'f' ? "false" : "null";
        int64_t length = (int64_t)strlen(word);
        if (build->at + length > build->length || memcmp(bytes + build->at, word, (size_t)length) != 0) {
            return false;
        }
        build->at += length;
        return true;
    }
    case '[':
    case '{': {
        bool object = first == '{';
        char close = object ? '}' : ']';
        if (++build->depth > JSON_BUILD_DEPTH) {
            return false;
        }
        build->at++;
        json_build_space(build);
        if (build->at < build->length && bytes[build->at] == close) {
            build->at++;
            build->depth--;
            return true;
        }
        for (;;) {
            if (object) {
                json_build_space(build);
                if (build->at >= build->length || bytes[build->at] != '"' ||
                    !json_skip_value(build)) {
                    return false;
                }
                json_build_space(build);
                if (build->at >= build->length || bytes[build->at] != ':') {
                    return false;
                }
                build->at++;
            }
            if (!json_skip_value(build)) {
                return false;
            }
            json_build_space(build);
            char next = build->at < build->length ? bytes[build->at] : 0;
            build->at++;
            if (next == close) {
                break;
            }
            if (next != ',') {
                return false;
            }
        }
        build->depth--;
        return true;
    }
    default: {
        double number;
        return json_build_number(build, &number);
    }
    }
}

// An object's key, from its opening quote: the bytes between the quotes
// when the key is plain ASCII without escapes (`*text` NULL), or the
// String `json_build_string` reads (`*text` set, to release). False when
// it is not a string.
static bool json_decode_key(JsonBuild *build, const char **key, int64_t *length, String **text) {
    const char *bytes = build->bytes;
    int64_t start = build->at + 1;
    int64_t at = start;
    while (at < build->length) {
        unsigned char byte = (unsigned char)bytes[at];
        if (byte == '"') {
            *key = bytes + start;
            *length = at - start;
            *text = NULL;
            build->at = at + 1;
            return true;
        }
        if (byte < 32 || byte >= 0x80 || byte == '\\') {
            break;
        }
        at++;
    }
    String *read = json_build_string(build);
    if (read == NULL) {
        return false;
    }
    *key = read->bytes;
    *length = read->length;
    *text = read;
    return true;
}

// Releases the fields of a class value being gathered (`filled` marks
// them), at `start` on the stack.
static void json_decode_drop_fields(JsonBuild *build, const JsonPlan *plan, int64_t start,
                                    uint64_t filled) {
    for (int64_t index = 0; index < plan->count; index++) {
        if (filled & ((uint64_t)1 << index)) {
            const JsonPlanField *field = &plan->fields[index];
            if (field->plan->info->release != NULL) {
                field->plan->info->release(build->stack + start + field->offset);
            }
        }
    }
    build->stack_length = start;
}

static bool json_decode_object(JsonBuild *build, const JsonPlan *plan, void *out) {
    const char *bytes = build->bytes;
    if (build->at >= build->length || bytes[build->at] != '{' || ++build->depth > JSON_BUILD_DEPTH) {
        return false;
    }
    build->at++;
    // The fields are gathered in place, in an object's layout on the
    // stack, and moved into the object once all are read.
    int64_t start = build->stack_length;
    memset(json_build_push(build, plan->size), 0, (size_t)plan->size);
    uint64_t filled = 0;
    int64_t next_field = 0;
    json_build_space(build);
    if (build->at < build->length && bytes[build->at] == '}') {
        build->at++;
    } else {
        for (;;) {
            json_build_space(build);
            const char *key;
            int64_t length;
            String *text;
            if (build->at >= build->length || bytes[build->at] != '"' ||
                !json_decode_key(build, &key, &length, &text)) {
                json_decode_drop_fields(build, plan, start, filled);
                return false;
            }
            // Keys usually come in the class's order: look from the one
            // after the last first.
            int64_t found = -1;
            for (int64_t step = 0; step < plan->count; step++) {
                int64_t index = (next_field + step) % plan->count;
                const JsonPlanField *field = &plan->fields[index];
                if (field->length == length && memcmp(field->name, key, (size_t)length) == 0) {
                    found = index;
                    break;
                }
            }
            if (text != NULL) {
                destrier_release(text);
            }
            json_build_space(build);
            if (build->at >= build->length || bytes[build->at] != ':') {
                json_decode_drop_fields(build, plan, start, filled);
                return false;
            }
            build->at++;
            bool read;
            if (found < 0) {
                read = json_skip_value(build);
            } else if (filled & ((uint64_t)1 << found)) {
                read = false;  // given twice: the reader takes the first
            } else {
                const JsonPlanField *field = &plan->fields[found];
                _Alignas(16) char value[JSON_SLOT];
                read = json_decode_value(build, field->plan, value);
                if (read) {
                    memcpy(build->stack + start + field->offset, value,
                           (size_t)field->plan->info->size);
                    filled |= (uint64_t)1 << found;
                    next_field = found + 1;
                }
            }
            if (!read) {
                json_decode_drop_fields(build, plan, start, filled);
                return false;
            }
            json_build_space(build);
            char next = build->at < build->length ? bytes[build->at] : 0;
            build->at++;
            if (next == '}') {
                break;
            }
            if (next != ',') {
                json_decode_drop_fields(build, plan, start, filled);
                return false;
            }
        }
    }
    for (int64_t index = 0; index < plan->count; index++) {
        if (!(filled & ((uint64_t)1 << index)) && !plan->fields[index].missing) {
            json_decode_drop_fields(build, plan, start, filled);
            return false;
        }
    }
    build->depth--;
    char *object = destrier_allocate(plan->size, plan->drop);
    if (plan->count > 0) {
        // Everything from the first field on, after the object's count and
        // drop function (the first field may sit inside the padding
        // `sizeof(Object)` counts, where pointers are 4 bytes).
        int64_t first = plan->size;
        for (int64_t index = 0; index < plan->count; index++) {
            if (plan->fields[index].offset < first) {
                first = plan->fields[index].offset;
            }
        }
        memcpy(object + first, build->stack + start + first, (size_t)(plan->size - first));
    }
    build->stack_length = start;
    *(void **)out = object;
    return true;
}

static bool json_decode_value(JsonBuild *build, const JsonPlan *plan, void *out) {
    json_build_space(build);
    if (build->at >= build->length) {
        return false;
    }
    const char *bytes = build->bytes;
    char first = bytes[build->at];
    switch (plan->kind) {
    case PLAN_INT:
    case PLAN_FLOAT: {
        if (first != '-' && (first < '0' || first > '9')) {
            return false;
        }
        double number;
        if (!json_build_number(build, &number)) {
            return false;
        }
        if (plan->kind == PLAN_FLOAT) {
            *(double *)out = number;
            return true;
        }
        // As `whole` in json.dst: no fraction, and exact in a Float.
        if (floor(number) != number || !(fabs(number) < 9007199254740992.0)) {
            return false;
        }
        *(int64_t *)out = destrier_int_from_i64((int64_t)number);
        return true;
    }
    case PLAN_BOOL: {
        if (build->at + 4 <= build->length && memcmp(bytes + build->at, "true", 4) == 0) {
            build->at += 4;
            *(bool *)out = true;
            return true;
        }
        if (build->at + 5 <= build->length && memcmp(bytes + build->at, "false", 5) == 0) {
            build->at += 5;
            *(bool *)out = false;
            return true;
        }
        return false;
    }
    case PLAN_STRING: {
        if (first != '"') {
            return false;
        }
        String *text = json_build_string(build);
        if (text == NULL) {
            return false;
        }
        *(String **)out = text;
        return true;
    }
    case PLAN_OPTIONAL: {
        memset(out, 0, (size_t)plan->size);
        if (first == 'n') {
            if (build->at + 4 > build->length || memcmp(bytes + build->at, "null", 4) != 0) {
                return false;
            }
            build->at += 4;
            return true;
        }
        if (!json_decode_value(build, plan->inner, (char *)out + plan->offset)) {
            return false;
        }
        *(bool *)out = true;
        return true;
    }
    case PLAN_LIST: {
        if (first != '[' || ++build->depth > JSON_BUILD_DEPTH) {
            return false;
        }
        build->at++;
        const TypeInfo *item = plan->inner->info;
        int64_t start = build->stack_length;
        json_build_space(build);
        if (build->at < build->length && bytes[build->at] == ']') {
            build->at++;
        } else {
            for (;;) {
                _Alignas(16) char value[JSON_SLOT];
                if (!json_decode_value(build, plan->inner, value)) {
                    json_decode_drop(build, start, item);
                    return false;
                }
                memcpy(json_build_push(build, item->size), value, (size_t)item->size);
                json_build_space(build);
                char next = build->at < build->length ? bytes[build->at] : 0;
                build->at++;
                if (next == ']') {
                    break;
                }
                if (next != ',') {
                    json_decode_drop(build, start, item);
                    return false;
                }
            }
        }
        build->depth--;
        *(List **)out = json_build_list(build, start, item);
        return true;
    }
    case PLAN_CLASS:
        return json_decode_object(build, plan, out);
    default:
        return false;
    }
}

// The value of a JSON text read with `plan` as a list of one value (of
// type `info`); an empty list when there is no plan or the reading gives
// up (json.dst then reads the text the usual way).
List *destrier_json_decode(String *text, const JsonPlan *plan, const TypeInfo *info) {
    if (plan == NULL || info->size > JSON_SLOT) {
        return destrier_list_new(info, 0);
    }
    JsonBuild build = {
        .bytes = text->bytes,
        .length = text->length,
    };
    _Alignas(16) char value[JSON_SLOT];
    bool read = json_decode_value(&build, plan, value);
    if (read) {
        json_build_space(&build);
        if (build.at < build.length) {
            if (info->release != NULL) {
                info->release(value);
            }
            read = false;
        }
    }
    free(build.buffer);
    free(build.stack);
    for (int index = 0; index < JSON_SEEN; index++) {
        if (build.seen[index] != NULL) {
            destrier_release(build.seen[index]);
        }
    }
    List *result = destrier_list_new(info, read ? 1 : 0);
    if (read) {
        memcpy(result->data, value, (size_t)info->size);
    }
    return result;
}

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
    if (handle == NULL) {
        handle = curl.easy_init();
    }
    if (handle == NULL) {
        *error = string_from_c("cannot start an HTTP request");
        return NULL;
    }
    String *answer = http_exchange(&curl, handle, method, url, headers, body, timeout_word, error);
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
        calls->easy_setopt(handle, CURL_PROTOCOLS, CURL_HTTP_AND_HTTPS);
        calls->easy_setopt(handle, CURL_REDIR_PROTOCOLS, CURL_HTTP_AND_HTTPS);
    }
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

// ----- Library: lists --------------------------------------------------------

typedef bool (*EqualFunction)(void *left, void *right);
typedef int64_t (*CompareFunction)(void *left, void *right);

static inline char *element_at(const List *list, int64_t index) {
    return (char *)list->data + index * list->element->size;
}

static inline void retain_element(const TypeInfo *element, void *slot) {
    if (element->retain != NULL) {
        element->retain(slot);
    }
}

// A new list holding (retained) copies of `count` elements from `first`.
static List *copy_elements(const TypeInfo *element, const char *first, int64_t count) {
    List *copy = destrier_list_new(element, count);
    memcpy(copy->data, first, (size_t)(count * element->size));
    for (int64_t index = 0; index < count; index++) {
        retain_element(element, copy->data + index * element->size);
    }
    return copy;
}

// Elements from `start` up to (not including) `end`, both clamped.
List *destrier_list_slice(List *list, int64_t start, int64_t end) {
    if (start < 0) {
        start = 0;
    }
    if (end > list->length) {
        end = list->length;
    }
    if (end <= start) {
        return destrier_list_new(list->element, 0);
    }
    if (start == 0 && end == list->length) {
        destrier_retain(list);
        return list;
    }
    return copy_elements(list->element, element_at(list, start), end - start);
}

List *destrier_list_reversed(List *list);

// The last `count` items, the last one first.
List *destrier_list_last_reversed(List *list, int64_t count) {
    int64_t length = list->length;
    int64_t start = count <= 0 ? length : count >= length ? 0 : length - count;
    if (start == 0) {
        return destrier_list_reversed(list);
    }
    List *last = destrier_list_slice(list, start, length);
    List *reversed = destrier_list_reversed(last);
    destrier_release(last);
    return reversed;
}

List *destrier_list_reversed(List *list) {
    int64_t size = list->element->size;
    List *reversed = destrier_list_new(list->element, list->length);
    if (size == 8) {
        const uint64_t *from = (const uint64_t *)list->data;
        uint64_t *to = (uint64_t *)reversed->data;
        uint64_t all = 1;
        for (int64_t index = 0; index < list->length; index++) {
            to[list->length - 1 - index] = from[index];
            all &= from[index];
        }
        // Small Ints (low bit set) hold nothing to retain.
        bool plain = list->element->retain == destrier_retain_int_slot && (all & 1);
        if (list->element->retain != NULL && !plain) {
            for (int64_t index = 0; index < list->length; index++) {
                slot_retain(list->element, &to[index]);
            }
        }
        return reversed;
    }
    for (int64_t index = 0; index < list->length; index++) {
        char *slot = reversed->data + (list->length - 1 - index) * size;
        memcpy(slot, element_at(list, index), (size_t)size);
        retain_element(list->element, slot);
    }
    return reversed;
}

// A copy with `item` (owned, moved in) added at the end.
List *destrier_list_append(List *list, void *item) {
    int64_t size = list->element->size;
    List *longer = destrier_list_new(list->element, list->length + 1);
    memcpy(longer->data, list->data, (size_t)(list->length * size));
    for (int64_t index = 0; index < list->length; index++) {
        retain_element(list->element, longer->data + index * size);
    }
    memcpy(longer->data + list->length * size, item, (size_t)size);
    return longer;
}

// The bytes a block from `malloc` really holds, or 0 when unknown.
static size_t usable_bytes(void *memory) {
#if defined(DESTRIER_MIMALLOC)
    return mi_usable_size(memory);
#elif defined(__GLIBC__)
    return malloc_usable_size(memory);
#elif defined(__APPLE__)
    return malloc_size(memory);
#else
    (void)memory;
    return 0;
#endif
}

// Like `destrier_list_append`, but `list` is owned and given up (the compiler
// passes a binding read for the last time, see src/codegen/reuse.rs). When
// nothing else holds it (its count is 1), the item is added in place: the
// list grows into the room its memory block has, or doubles, so that
// building a list one item at a time takes linear time. Nothing else can
// see the change.
List *destrier_list_append_owned(List *list, void *item) {
    if (atomic_load_explicit(&list->header.count, memory_order_acquire) != 1) {
        List *longer = destrier_list_append(list, item);
        destrier_release(list);
        return longer;
    }
    int64_t size = list->element->size;
    size_t needed = sizeof(List) + (size_t)((list->length + 1) * size);
    if (usable_bytes(list) < needed) {
        size_t grown = sizeof(List) + (size_t)(list->length * 2 * size);
        if (grown < needed) {
            grown = needed;
        }
        list = object_resize(list, grown);
    }
    memcpy(list->data + list->length * size, item, (size_t)size);
    list->length++;
    return list;
}

List *destrier_list_append_all(List *list, List *other) {
    if (other->length == 0) {
        destrier_retain(list);
        return list;
    }
    if (list->length == 0) {
        destrier_retain(other);
        return other;
    }
    int64_t size = list->element->size;
    List *joined = destrier_list_new(list->element, list->length + other->length);
    memcpy(joined->data, list->data, (size_t)(list->length * size));
    memcpy(joined->data + list->length * size, other->data, (size_t)(other->length * size));
    for (int64_t index = 0; index < joined->length; index++) {
        retain_element(list->element, joined->data + index * size);
    }
    return joined;
}

// Like `destrier_list_append_all`, but `list` is owned and given up, as in
// `destrier_list_append_owned`: the items of `other` (borrowed) are added in
// place when nothing else holds the list.
List *destrier_list_append_all_owned(List *list, List *other) {
    if (other->length == 0) {
        return list;
    }
    if (atomic_load_explicit(&list->header.count, memory_order_acquire) != 1 ||
        list->length == 0) {
        List *joined = destrier_list_append_all(list, other);
        destrier_release(list);
        return joined;
    }
    int64_t size = list->element->size;
    int64_t length = list->length + other->length;
    size_t needed = sizeof(List) + (size_t)(length * size);
    if (usable_bytes(list) < needed) {
        size_t grown = sizeof(List) + (size_t)(list->length * 2 * size);
        if (grown < needed) {
            grown = needed;
        }
        list = object_resize(list, grown);
    }
    memcpy(list->data + list->length * size, other->data, (size_t)(other->length * size));
    for (int64_t index = list->length; index < length; index++) {
        retain_element(list->element, list->data + index * size);
    }
    list->length = length;
    return list;
}

// The position of the first element equal to `item` (borrowed), or -1.
int64_t destrier_list_index_of(List *list, void *item, EqualFunction equal) {
    for (int64_t index = 0; index < list->length; index++) {
        if (equal(element_at(list, index), item)) {
            return index;
        }
    }
    return -1;
}

// `==` on two lists (borrowed): the same length and equal items in order.
bool destrier_list_equal(List *left, List *right, EqualFunction equal) {
    if (left->length != right->length) {
        return false;
    }
    for (int64_t index = 0; index < left->length; index++) {
        if (!equal(element_at(left, index), element_at(right, index))) {
            return false;
        }
    }
    return true;
}

// Calls a test on each element in order. `mode` 0: the position of the first
// element that passes, 1: of the first that does not (-1 for none), 2: how
// many pass.
int64_t destrier_list_search(List *list, Closure *function, Adapter1 adapter, int64_t mode) {
    int64_t count = 0;
    int64_t size = list->element->size;
    for (int64_t index = 0; index < list->length; index++) {
        char argument[size];
        memcpy(argument, element_at(list, index), (size_t)size);
        retain_element(list->element, argument);
        bool passed = false;
        adapter(function, argument, &passed);
        if (mode == 2) {
            count += passed;
        } else if (passed == (mode == 0)) {
            return index;
        }
    }
    return mode == 2 ? count : -1;
}

// The items of a list of lists, in one list.
List *destrier_list_flatten(List *lists, const TypeInfo *element) {
    int64_t length = 0;
    for (int64_t index = 0; index < lists->length; index++) {
        length += (*(List **)element_at(lists, index))->length;
    }
    List *joined = destrier_list_new(element, length);
    char *next = joined->data;
    for (int64_t index = 0; index < lists->length; index++) {
        List *list = *(List **)element_at(lists, index);
        size_t size = (size_t)(list->length * element->size);
        memcpy(next, list->data, size);
        for (int64_t item = 0; item < list->length; item++) {
            retain_element(element, element_at(list, item));
        }
        next += size;
    }
    joined->length = length;
    return joined;
}

// Sorting (spec-questions item 167). `sorted` sorts the elements
// themselves, not their positions: a copy of the list (or the list itself,
// when the caller gives up the only reference to it) is merge sorted in
// place, so that no comparison has to look an element up through its
// position and no list is gathered at the end. `sorted_by` sorts positions
// by the keys, which it computes once each. Both are stable: runs of
// SORT_RUN elements are first sorted by insertion, then merged, the halves
// taking turns between the data and one scratch buffer (no copy back after
// every pass), and two runs already in order are not merged at all. A list
// of small `Int`s, the commonest sort, is sorted by radix instead.

#define SORT_RUN 24

// Whether `left` (taken first) and `right` are out of order: `right` must
// go before `left`, so a stable sort moves it only then.
#define SORT_BEFORE(order_of) (descending ? (order_of) > 0 : (order_of) < 0)

// Sorts `count` slots of `size` bytes at `data`, stable, comparing the slots
// themselves with `compare`. Always inlined, so that each caller passing a
// known comparison and size compares and moves directly.
//
// With `exact`, runs are one element long and every merge compares: the
// order of the merge sort before item 167, which a comparison that is not a
// total order (NaN, equal to every number) needs to give the same list.
static inline __attribute__((always_inline)) void sort_slots_with(
    char *data, int64_t count, int64_t size, CompareFunction compare, int64_t descending,
    bool exact) {
    if (count < 2) {
        return;
    }
    int64_t run = exact ? 1 : SORT_RUN;
    char held[size];
    for (int64_t low = 0; low < count && !exact; low += SORT_RUN) {
        int64_t high = low + SORT_RUN < count ? low + SORT_RUN : count;
        for (int64_t index = low + 1; index < high; index++) {
            char *slot = data + index * size;
            if (!SORT_BEFORE(compare(slot, slot - size))) {
                continue;
            }
            memcpy(held, slot, (size_t)size);
            int64_t into = index - 1;
            while (into > low && SORT_BEFORE(compare(held, data + (into - 1) * size))) {
                into--;
            }
            memmove(data + (into + 1) * size, data + into * size, (size_t)((index - into) * size));
            memcpy(data + into * size, held, (size_t)size);
        }
    }
    if (count <= run) {
        return;
    }
    char *scratch = allocate_bytes((size_t)(count * size));
    char *from = data;
    char *to = scratch;
    for (int64_t width = run; width < count; width *= 2) {
        for (int64_t low = 0; low < count; low += 2 * width) {
            int64_t middle = low + width < count ? low + width : count;
            int64_t high = low + 2 * width < count ? low + 2 * width : count;
            if (middle == high ||
                (!exact && !SORT_BEFORE(compare(from + middle * size, from + (middle - 1) * size)))) {
                // One run, or two already in order.
                memcpy(to + low * size, from + low * size, (size_t)((high - low) * size));
                continue;
            }
            int64_t left = low;
            int64_t right = middle;
            char *out = to + low * size;
            while (left < middle && right < high) {
                // Take from the right only when it goes strictly first.
                if (SORT_BEFORE(compare(from + right * size, from + left * size))) {
                    memcpy(out, from + right * size, (size_t)size);
                    right++;
                } else {
                    memcpy(out, from + left * size, (size_t)size);
                    left++;
                }
                out += size;
            }
            memcpy(out, from + left * size, (size_t)((middle - left) * size));
            out += (middle - left) * size;
            memcpy(out, from + right * size, (size_t)((high - right) * size));
        }
        char *swap = from;
        from = to;
        to = swap;
    }
    if (from != data) {
        memcpy(data, from, (size_t)(count * size));
    }
    free(scratch);
}

int64_t destrier_compare_int(void *left, void *right);
int64_t destrier_compare_float(void *left, void *right);
int64_t destrier_compare_string(void *left, void *right);

// Two Int words: small ones compare here, big ones in the runtime.
static inline int64_t compare_int_words(void *left, void *right) {
    int64_t a = *(int64_t *)left, b = *(int64_t *)right;
    if (is_small(a) && is_small(b)) {
        return a < b ? -1 : a > b ? 1 : 0;
    }
    return destrier_int_compare(a, b);
}

static inline int64_t compare_float_values(void *left, void *right) {
    double a = *(double *)left;
    double b = *(double *)right;
    return a < b ? -1 : (a > b ? 1 : 0);
}

// Small `Int` words, in increasing order, by radix (least significant digit
// first, at most 8 bits at a time with the differing bits shared out evenly
// between the digits, skipping those all words share: 256 buckets stay in
// cache where 2048 did not). A small
// word is the number shifted left with 1 below, so words keep the order of
// their numbers; flipping the sign bit makes that the order of their bits.
#define RADIX_BITS 8

static void radix_sort_bits(uint64_t *bits, int64_t *positions, int64_t count) {
    // Only the bits that differ between the words are sorted on: small
    // numbers (the common case) need two or three digits of the six, and
    // an Int word's tag bit is always the same.
    uint64_t varying = 0;
    for (int64_t index = 0; index < count; index++) {
        varying |= bits[index] ^ bits[0];
    }
    if (varying == 0) {
        return;
    }
    int low = __builtin_ctzll(varying);
    int high = 64 - __builtin_clzll(varying);
    int digits = (high - low + RADIX_BITS - 1) / RADIX_BITS;
    // The bits shared out evenly: 20 bits are two digits of 10, whose
    // buckets stay in cache better than 11 and 9.
    int width = (high - low + digits - 1) / digits;
    uint32_t (*counts)[1 << RADIX_BITS] = calloc((size_t)digits, sizeof(uint32_t[1 << RADIX_BITS]));
    if (counts == NULL) {
        out_of_memory();
    }
    const uint64_t mask = ((uint64_t)1 << width) - 1;
    for (int64_t index = 0; index < count; index++) {
        for (int digit = 0; digit < digits; digit++) {
            counts[digit][(bits[index] >> (low + digit * width)) & mask]++;
        }
    }
    uint64_t *scratch = allocate_bytes((size_t)count * sizeof(uint64_t));
    int64_t *scratch_positions =
        positions != NULL ? allocate_bytes((size_t)count * sizeof(int64_t)) : NULL;
    uint64_t *from = bits;
    uint64_t *to = scratch;
    int64_t *from_positions = positions;
    int64_t *to_positions = scratch_positions;
    for (int digit = 0; digit < digits; digit++) {
        int shift = low + digit * width;
        uint32_t *count_of = counts[digit];
        if (count_of[(bits[0] >> shift) & mask] == (uint32_t)count) {
            continue;  // every word has this digit
        }
        uint32_t start = 0;
        for (uint64_t bucket = 0; bucket <= mask; bucket++) {
            uint32_t here = count_of[bucket];
            count_of[bucket] = start;
            start += here;
        }
        for (int64_t index = 0; index < count; index++) {
            uint32_t into = count_of[(from[index] >> shift) & mask]++;
            to[into] = from[index];
            if (positions != NULL) {
                to_positions[into] = from_positions[index];
            }
        }
        uint64_t *swap = from;
        from = to;
        to = swap;
        int64_t *swap_positions = from_positions;
        from_positions = to_positions;
        to_positions = swap_positions;
    }
    if (from != bits) {
        memcpy(bits, from, (size_t)count * sizeof(uint64_t));
        if (positions != NULL) {
            memcpy(positions, from_positions, (size_t)count * sizeof(int64_t));
        }
    }
    free(scratch);
    free(scratch_positions);
    free(counts);
}

// Whether a NaN is among `count` slots of `size` bytes (a Float first).
static bool any_nan(const char *slots, int64_t count, int64_t size) {
    bool found = false;
    for (int64_t index = 0; index < count; index++) {
        double value;
        memcpy(&value, slots + index * size, sizeof value);
        found |= isnan(value);
    }
    return found;
}

// Whether all `count` Int words at `words` are small.
static bool all_small(const int64_t *words, int64_t count) {
    bool small = true;
    for (int64_t index = 0; index < count; index++) {
        small &= is_small(words[index]);
    }
    return small;
}

// The bits of a small Int word, in the order of its number (or the
// opposite order).
static inline uint64_t radix_bits(int64_t word, int64_t descending) {
    uint64_t bits = (uint64_t)word ^ ((uint64_t)1 << 63);
    return descending ? ~bits : bits;
}

// Radix sorts count in 32 bits.
#define RADIX_SMALLEST 64
#define RADIX_LARGEST ((int64_t)UINT32_MAX)

// Sorts the elements of a list no other value can see, in place.
static void sort_elements(List *list, CompareFunction compare) {
    int64_t count = list->length;
    if (compare == destrier_compare_int) {
        int64_t *words = (int64_t *)list->data;
        if (count >= RADIX_SMALLEST && count <= RADIX_LARGEST && all_small(words, count)) {
            // The bits sorted are the words, with the sign bit flipped.
            for (int64_t index = 0; index < count; index++) {
                words[index] = (int64_t)radix_bits(words[index], 0);
            }
            radix_sort_bits((uint64_t *)words, NULL, count);
            for (int64_t index = 0; index < count; index++) {
                words[index] = (int64_t)radix_bits(words[index], 0);
            }
        } else {
            sort_slots_with(list->data, count, 8, compare_int_words, 0, false);
        }
    } else if (compare == destrier_compare_float) {
        if (any_nan(list->data, count, 8)) {
            sort_slots_with(list->data, count, 8, compare_float_values, 0, true);
        } else {
            sort_slots_with(list->data, count, 8, compare_float_values, 0, false);
        }
    } else if (list->element->size == 8) {
        sort_slots_with(list->data, count, 8, compare, 0, false);
    } else {
        sort_slots_with(list->data, count, list->element->size, compare, 0, false);
    }
}

// Whether `list` is owned by the caller and by nothing else, so that it can
// change in place (as in `destrier_list_append_owned`).
static bool list_alone(List *list, int64_t owned) {
    return owned && atomic_load_explicit(&list->header.count, memory_order_acquire) == 1;
}

// `list.sorted()`. With `owned`, the caller gives up its reference (a
// temporary or a binding read for the last time, see src/codegen/reuse.rs),
// and a list nothing else holds is sorted in place.
List *destrier_list_sorted(List *list, CompareFunction compare, int64_t owned) {
    List *sorted = list;
    if (!list_alone(list, owned)) {
        sorted = copy_elements(list->element, list->data, list->length);
        if (owned) {
            destrier_release(list);
        }
    }
    sort_elements(sorted, compare);
    return sorted;
}

// The positions `0..count` in the order of their keys (`count` keys of
// `key_size` bytes at `keys`), stable. Small `Int` keys are sorted by radix,
// others as records of the key followed by its position, so that comparing
// two never looks a key up through its position.
static void sort_keyed(int64_t *order, const char *keys, int64_t count, int64_t key_size,
                       CompareFunction compare, int64_t descending) {
    if (compare == destrier_compare_int && count >= RADIX_SMALLEST && count <= RADIX_LARGEST &&
        all_small((const int64_t *)keys, count)) {
        uint64_t *bits = allocate_bytes((size_t)count * sizeof(uint64_t));
        for (int64_t index = 0; index < count; index++) {
            bits[index] = radix_bits(((const int64_t *)keys)[index], descending);
            order[index] = index;
        }
        radix_sort_bits(bits, order, count);
        free(bits);
        return;
    }
    int64_t record = (key_size + 7) / 8 * 8 + 8;
    char *records = allocate_bytes((size_t)((count > 0 ? count : 1) * record));
    for (int64_t index = 0; index < count; index++) {
        memcpy(records + index * record, keys + index * key_size, (size_t)key_size);
        memcpy(records + index * record + record - 8, &index, 8);
    }
    if (compare == destrier_compare_int && record == 16) {
        sort_slots_with(records, count, 16, compare_int_words, descending, false);
    } else if (compare == destrier_compare_float && record == 16) {
        if (any_nan(records, count, 16)) {
            sort_slots_with(records, count, 16, compare_float_values, descending, true);
        } else {
            sort_slots_with(records, count, 16, compare_float_values, descending, false);
        }
    } else if (record == 16) {
        sort_slots_with(records, count, 16, compare, descending, false);
    } else {
        sort_slots_with(records, count, record, compare, descending, false);
    }
    for (int64_t index = 0; index < count; index++) {
        memcpy(&order[index], records + index * record + record - 8, 8);
    }
    free(records);
}

// Sorted by the key the function gives for each element, computed once each.
List *destrier_list_sorted_by(List *list, Closure *function, Adapter1 adapter,
                              const TypeInfo *key_type, CompareFunction compare,
                              int64_t descending, int64_t owned) {
    int64_t count = list->length;
    int64_t size = list->element->size;
    int64_t key_size = key_type->size;
    char *keys = allocate_bytes((size_t)(count > 0 ? count : 1) * (size_t)key_size);
    for (int64_t index = 0; index < count; index++) {
        char argument[size];
        memcpy(argument, element_at(list, index), (size_t)size);
        retain_element(list->element, argument);
        adapter(function, argument, keys + index * key_size);
    }
    int64_t *order = allocate_bytes((size_t)(count > 0 ? count : 1) * sizeof(int64_t));
    sort_keyed(order, keys, count, key_size, compare, descending);
    List *sorted = destrier_list_new(list->element, count);
    for (int64_t index = 0; index < count; index++) {
        memcpy(sorted->data + index * size, element_at(list, order[index]), (size_t)size);
    }
    if (list_alone(list, owned)) {
        // The elements' references move: the old list goes without them.
        list->length = 0;
        destrier_release(list);
    } else {
        for (int64_t index = 0; index < count; index++) {
            retain_element(list->element, sorted->data + index * size);
        }
        if (owned) {
            destrier_release(list);
        }
    }
    if (key_type->release != NULL) {
        for (int64_t index = 0; index < count; index++) {
            key_type->release(keys + index * key_size);
        }
    }
    free(keys);
    free(order);
    return sorted;
}

// `list.minimum_by(key)` and `maximum_by`: the position of the first item
// whose key is the smallest (or, `want_larger`, the largest), or -1 for an
// empty list. Each key is computed once.
int64_t destrier_list_extreme_by(List *list, Closure *function, Adapter1 adapter,
                                 const TypeInfo *key_type, CompareFunction compare,
                                 int64_t want_larger) {
    int64_t count = list->length;
    if (count == 0) {
        return -1;
    }
    int64_t size = list->element->size;
    int64_t key_size = key_type->size;
    char *keys = allocate_bytes((size_t)key_size * 2);
    char *best_key = keys, *key = keys + key_size;
    int64_t best = 0;
    for (int64_t index = 0; index < count; index++) {
        char argument[size];
        memcpy(argument, element_at(list, index), (size_t)size);
        retain_element(list->element, argument);
        adapter(function, argument, index == 0 ? best_key : key);
        if (index == 0) {
            continue;
        }
        int64_t order = compare(key, best_key);
        if (want_larger ? order > 0 : order < 0) {
            char *swap = best_key;
            best_key = key;
            key = swap;
            best = index;
        }
        if (key_type->release != NULL) {
            key_type->release(key);
        }
    }
    if (key_type->release != NULL) {
        key_type->release(best_key);
    }
    free(keys);
    return best;
}

// The order of two lists used as sort keys: by their first items that
// differ, and a list that is the start of the other comes first.
int64_t destrier_list_compare(List *left, List *right, CompareFunction compare) {
    int64_t shared = left->length < right->length ? left->length : right->length;
    for (int64_t index = 0; index < shared; index++) {
        int64_t order = compare(element_at(left, index), element_at(right, index));
        if (order != 0) {
            return order;
        }
    }
    return left->length < right->length ? -1 : left->length > right->length ? 1 : 0;
}

// The position of the first largest (`want_larger`) or smallest element, or
// -1 for an empty list.
int64_t destrier_list_extreme(List *list, CompareFunction compare, int64_t want_larger) {
    if (list->length == 0) {
        return -1;
    }
    int64_t best = 0;
    if (compare == destrier_compare_int) {
        // Small Int words are in the order of their numbers: one pass finds
        // the best word and whether all were small.
        // Four running values, without positions, keep the loop free of
        // one long chain; a second pass finds the first position holding
        // the best.
        const int64_t *words = (const int64_t *)list->data;
        int64_t length = list->length;
        int64_t lanes[4] = {words[0], words[0], words[0], words[0]};
        int64_t small[4] = {words[0], words[0], words[0], words[0]};
        int64_t index = 0;
        if (want_larger) {
            for (; index + 4 <= length; index += 4) {
                for (int lane = 0; lane < 4; lane++) {
                    int64_t word = words[index + lane];
                    lanes[lane] = word > lanes[lane] ? word : lanes[lane];
                    small[lane] &= word;
                }
            }
        } else {
            for (; index + 4 <= length; index += 4) {
                for (int lane = 0; lane < 4; lane++) {
                    int64_t word = words[index + lane];
                    lanes[lane] = word < lanes[lane] ? word : lanes[lane];
                    small[lane] &= word;
                }
            }
        }
        for (; index < length; index++) {
            int64_t word = words[index];
            lanes[0] = (want_larger ? word > lanes[0] : word < lanes[0]) ? word : lanes[0];
            small[0] &= word;
        }
        int64_t value = lanes[0];
        for (int lane = 1; lane < 4; lane++) {
            value = (want_larger ? lanes[lane] > value : lanes[lane] < value) ? lanes[lane] : value;
        }
        if (is_small(small[0] & small[1] & small[2] & small[3])) {
            while (words[best] != value) {
                best++;
            }
            return best;
        }
    }
    for (int64_t index = 1; index < list->length; index++) {
        int64_t order = compare(element_at(list, index), element_at(list, best));
        if (want_larger ? order > 0 : order < 0) {
            best = index;
        }
    }
    return best;
}

String *destrier_list_join(List *list, String *separator) {
    String **items = (String **)list->data;
    int64_t length = list->length > 0 ? separator->length * (list->length - 1) : 0;
    for (int64_t index = 0; index < list->length; index++) {
        length += items[index]->length;
    }
    String *joined = destrier_allocate((int64_t)sizeof(String) + length + 1, NULL);
    joined->length = length;
    int64_t written = 0;
    for (int64_t index = 0; index < list->length; index++) {
        if (index > 0) {
            memcpy(joined->bytes + written, separator->bytes, (size_t)separator->length);
            written += separator->length;
        }
        memcpy(joined->bytes + written, items[index]->bytes, (size_t)items[index]->length);
        written += items[index]->length;
    }
    joined->bytes[length] = '\0';
    return joined;
}

int64_t destrier_list_sum_int(List *list) {
    int64_t *items = (int64_t *)list->data;
    int64_t total = small_word(0);
    for (int64_t index = 0; index < list->length; index++) {
        int64_t next = destrier_int_add(total, items[index]);
        destrier_int_release(total);
        total = next;
    }
    return total;
}

double destrier_list_sum_float(List *list) {
    double *items = (double *)list->data;
    double total = 0.0;
    for (int64_t index = 0; index < list->length; index++) {
        total += items[index];
    }
    return total;
}

// Comparisons the compiler passes for basic element types.
int64_t destrier_compare_int(void *left, void *right) {
    return destrier_int_compare(*(int64_t *)left, *(int64_t *)right);
}

int64_t destrier_compare_float(void *left, void *right) {
    double a = *(double *)left;
    double b = *(double *)right;
    return a < b ? -1 : (a > b ? 1 : 0);
}

int64_t destrier_compare_string(void *left, void *right) {
    return destrier_string_compare(*(String **)left, *(String **)right);
}

// ----- Library: maps and sets ------------------------------------------------
//
// `Map<K, V>` and `Set<T>` are persistent balanced (AVL) trees ordered by key,
// so a copy with one more entry shares all but one path with the original,
// and keys come out in order. Nodes are shared between maps and counted like
// any object. A set is a map whose values take no room.

// The key and value types of a map's nodes, one pair for each pair of
// types (`map_types`), so a node keeps one pointer for both.
typedef struct MapTypes {
    const TypeInfo *key_type;
    const TypeInfo *value_type;
} MapTypes;

// A node is laid out so that what a lookup reads at each step (both
// children, the key's summary and the key itself, at most 8 bytes for every
// key type) is 32 bytes in a row, so it rarely spans two cache lines.
typedef struct MapNode {
    Object header;
    const MapTypes *types;
    int16_t height;
    // For string keys: `key_word` is 8 bytes of the key from byte
    // `key_skip`, and `key_length` its length (at most
    // UINT32_MAX, enough to compare with keys of up to `key_skip` + 8
    // bytes); see `compare_to_node`. A lookup rarely has to read the key
    // itself. For class keys, see `packed_key`.
    uint16_t key_skip;
    uint32_t key_length;
    struct MapNode *left;
    struct MapNode *right;
    uint64_t key_word;
    // The key, then the value at `value_offset`.
    _Alignas(8) char entry[];
} MapNode;

// An AVL tree of n nodes is at most 1.45 log2(n + 2) high, so a path never
// has more nodes than this in any tree that fits in memory.
#define MAP_PATH_LIMIT 96

typedef struct Map {
    Object header;
    const TypeInfo *key_type;
    const TypeInfo *value_type;
    const MapTypes *types;
    CompareFunction compare;
    MapNode *root;
    int64_t length;
    // Changes whenever the tree may have changed in place or had nodes
    // shared with another map (`restamp`): a lookup's `last_found` is
    // still good while the stamp it read stays. Never the same for two
    // maps, so a new map at the address of a freed one is told apart.
    _Atomic uint64_t stamp;
} Map;

// Read by the lookups the compiler generates for class keys, which mirror
// `Object`, `Map` and `MapNode` field by field (src/codegen/library.rs,
// `class_find_function`): a change to these structs goes there too.
_Static_assert(offsetof(Map, root) == sizeof(Object) + 4 * sizeof(void *), "Map changed");
_Static_assert(offsetof(Map, stamp) == offsetof(Map, length) + 8, "Map changed");
_Static_assert(offsetof(MapNode, left) == sizeof(Object) + sizeof(void *) + 8, "MapNode changed");
_Static_assert(offsetof(MapNode, entry) == offsetof(MapNode, key_word) + 8, "MapNode changed");

// Stamps: each thread hands out its own block of numbers, so no stamp is
// given twice and making one takes no atomic step.
#define STAMP_BLOCK_BITS 40
static _Atomic uint64_t stamp_blocks;
static _Thread_local uint64_t next_stamp;

static inline uint64_t fresh_stamp(void) {
    if (__builtin_expect((next_stamp & ((UINT64_C(1) << STAMP_BLOCK_BITS) - 1)) == 0, 0)) {
        next_stamp =
            (atomic_fetch_add_explicit(&stamp_blocks, 1, memory_order_relaxed) + 1)
            << STAMP_BLOCK_BITS;
        next_stamp++;
    }
    return next_stamp++;
}

// Gives `map` a new stamp, after a change to its tree or after its nodes
// were shared: a release store, so that a lookup reading the new stamp
// (acquire) sees the counts the sharing raised.
static inline void restamp(Map *map) {
    atomic_store_explicit(&map->stamp, fresh_stamp(), memory_order_release);
}

static const TypeInfo no_value = {0};

static inline int64_t value_offset(const TypeInfo *key_type) {
    return (key_type->size + 7) / 8 * 8;
}

static inline int64_t entry_size(const TypeInfo *key_type, const TypeInfo *value_type) {
    return value_offset(key_type) + value_type->size;
}

static void retain_entry(const TypeInfo *key_type, const TypeInfo *value_type, char *entry) {
    retain_element(key_type, entry);
    if (value_type->size > 0) {
        retain_element(value_type, entry + value_offset(key_type));
    }
}

static void release_entry(const TypeInfo *key_type, const TypeInfo *value_type, char *entry) {
    if (key_type->release != NULL) {
        key_type->release(entry);
    }
    if (value_type->size > 0 && value_type->release != NULL) {
        value_type->release(entry + value_offset(key_type));
    }
}

static const MapTypes no_types = {&no_value, &no_value};

// Pairs of types handed out by `map_types`: read without a lock, added under
// one. A program has a fixed number of map types, so the table never fills
// in practice; past that, maps get a pair of their own that is never freed.
#define MAP_TYPE_SLOTS 1024
static struct {
    MapTypes types;
    _Atomic bool ready;
} map_type_table[MAP_TYPE_SLOTS];
static pthread_mutex_t map_type_lock = PTHREAD_MUTEX_INITIALIZER;

static const MapTypes *map_types(const TypeInfo *key_type, const TypeInfo *value_type) {
    uint64_t hash = ((uint64_t)(uintptr_t)key_type * 0x9E3779B97F4A7C15u) ^
                    ((uint64_t)(uintptr_t)value_type * 0xC2B2AE3D27D4EB4Fu);
    size_t start = (size_t)(hash >> 40) % MAP_TYPE_SLOTS;
    for (int pass = 0; pass < 2; pass++) {
        if (pass == 1) {
            pthread_mutex_lock(&map_type_lock);
        }
        for (size_t step = 0; step < MAP_TYPE_SLOTS; step++) {
            size_t index = (start + step) % MAP_TYPE_SLOTS;
            if (!atomic_load_explicit(&map_type_table[index].ready, memory_order_acquire)) {
                if (pass == 0) {
                    break;
                }
                map_type_table[index].types.key_type = key_type;
                map_type_table[index].types.value_type = value_type;
                atomic_store_explicit(&map_type_table[index].ready, true, memory_order_release);
                pthread_mutex_unlock(&map_type_lock);
                return &map_type_table[index].types;
            }
            const MapTypes *types = &map_type_table[index].types;
            if (types->key_type == key_type && types->value_type == value_type) {
                if (pass == 1) {
                    pthread_mutex_unlock(&map_type_lock);
                }
                return types;
            }
        }
    }
    pthread_mutex_unlock(&map_type_lock);
    MapTypes *types = malloc(sizeof(MapTypes));
    if (types == NULL) {
        out_of_memory();
    }
    types->key_type = key_type;
    types->value_type = value_type;
    return types;
}

static void map_node_drop(Object *object) {
    MapNode *node = (MapNode *)object;
    release_entry(node->types->key_type, node->types->value_type, node->entry);
    destrier_release(node->left);
    destrier_release(node->right);
}

static void map_drop(Object *object) {
    destrier_release(((Map *)object)->root);
}

static inline int64_t node_height(const MapNode *node) {
    return node == NULL ? 0 : (int64_t)node->height;
}

// The map's key order, without a call for the usual key types.
static inline int64_t compare_keys(const Map *map, const void *left, const void *right) {
    if (map->compare == destrier_compare_string) {
        return string_order(*(String *const *)left, *(String *const *)right);
    }
    if (map->compare == destrier_compare_int) {
        int64_t a = *(const int64_t *)left;
        int64_t b = *(const int64_t *)right;
        if (is_small(a) && is_small(b)) {
            return a < b ? -1 : (a > b ? 1 : 0);
        }
    }
    return map->compare((void *)left, (void *)right);
}

// Class keys that `compare` orders by `Int` fields (`TypeInfo.first`): a node
// keeps those fields as one number in `key_word`, in the same order, with
// `key_length` 1, so that a step down the tree reads neither the key nor
// calls `compare`. Two fields fit when each takes 32 bits at most; a key that
// does not fit has `key_length` 0, and is compared as any other. False when
// the key does not fit.
static inline bool packed_key(const TypeInfo *type, const void *key, uint64_t *word) {
    const char *object = *(const char *const *)key;
    int64_t first = *(const int64_t *)(object + type->first);
    if (!is_small(first)) {
        return false;
    }
    if (type->second == 0) {
        *word = (uint64_t)first ^ ((uint64_t)1 << 63);
        return true;
    }
    int64_t second = *(const int64_t *)(object + type->second);
    if (!is_small(second) || first >> 32 != first >> 63 || second >> 32 != second >> 63) {
        return false;
    }
    *word = ((uint64_t)((uint32_t)(first >> 1) ^ UINT32_C(0x80000000)) << 32) |
            ((uint32_t)(second >> 1) ^ UINT32_C(0x80000000));
    return true;
}

// `packed_key` for the lookups the compiler generates.
int64_t destrier_packed_key(const TypeInfo *type, const void *key, uint64_t *word) {
    return packed_key(type, key, word);
}

// String keys are ordered by their bytes (`string_order`). Each node keeps
// 8 bytes of its key as a big-endian number, padded with zeros, and the
// key's length, so most steps down the tree compare two numbers and never
// read the node's key string, which is the cache miss that made lookups
// slow. The order is unchanged.
//
// Which 8 bytes: keys often share a long start ("customer_name",
// "customer_email", ...), where the first 8 bytes tell nothing apart. A
// lookup keeps how many bytes its key shares with the nearest smaller and
// the nearest larger key it passed (`KeyProbe`): every key in the subtree
// below lies between those two, so it shares at least the smaller of the
// two counts with the key looked up. A node keeps the 8 bytes after the
// start that all keys that can reach it share (`key_skip`, the bytes its
// two bounding keys share when it was placed; 0 for keys of up to 8
// bytes, whose first 8 bytes are the whole key), so a
// lookup that knows its key shares that start compares the next 8 bytes
// at once. Rotations give the nodes they move the skip of their new
// bounds. When the lookup cannot tell (on the two edges of the tree, which
// have one bound only, or at a node a removal moved up under wider bounds),
// it compares the strings from the start it knows is shared, which is always
// right: `key_skip` only decides how fast a step is, never its answer.
static inline bool string_keys(const Map *map) {
    return map->compare == destrier_compare_string;
}

// Bytes `skip` to `skip + 8` of `text` (which has at least `skip` bytes),
// big-endian, padded with zeros.
static inline uint64_t string_word(const String *text, int64_t skip) {
    uint64_t value = 0;
    int64_t left = text->length - skip;
    if (left >= 8) {
        memcpy(&value, text->bytes + skip, 8);
    } else if (text->length >= 8) {
        // The last 8 bytes, shifted down to the `left` wanted.
        memcpy(&value, text->bytes + text->length - 8, 8);
        value = left > 0 ? value >> (8 * (8 - left)) : 0;
    } else {
        for (int64_t index = 0; index < left; index++) {
            value |= (uint64_t)(unsigned char)text->bytes[skip + index] << (8 * index);
        }
    }
    return __builtin_bswap64(value);
}

#define KEY_SKIP_LIMIT UINT16_MAX

// A string key being looked up, inserted or removed, and what the steps
// so far learnt about it.
typedef struct KeyProbe {
    const void *key;
    // Whether `word` is the key's `packed_key`.
    bool packed;
    // The key's word at `skip` (see `string_word`): steps under one node
    // mostly use the same skip, so it is worked out again only on change.
    uint64_t word;
    int64_t skip;
    // Bytes the key shares with the nearest smaller (`low`) and larger
    // (`high`) key passed on the way down; 0 while there is none.
    int64_t low;
    int64_t high;
} KeyProbe;

static inline KeyProbe key_probe(const Map *map, const void *key) {
    KeyProbe probe = {.key = key};
    if (string_keys(map)) {
        probe.word = string_word(*(String *const *)key, 0);
    } else if (map->key_type->first != 0) {
        probe.packed = packed_key(map->key_type, key, &probe.word);
    }
    return probe;
}

// The skip a node placed where `probe` ended gets: the shared start of its
// two bounding keys.
static inline uint16_t probe_skip(const KeyProbe *probe) {
    int64_t shared = probe->low < probe->high ? probe->low : probe->high;
    return (uint16_t)(shared > KEY_SKIP_LIMIT ? KEY_SKIP_LIMIT : shared);
}

// The byte order of two strings that share their first `from` bytes, and
// how many bytes they share (`*shared`).
static inline int64_t string_order_from(const String *left, const String *right, int64_t from,
                                        int64_t *shared) {
    int64_t shorter = left->length < right->length ? left->length : right->length;
    if (left == right) {
        *shared = shorter;
        return 0;
    }
    int64_t index = from;
    for (; index + 8 <= shorter; index += 8) {
        uint64_t a, b;
        memcpy(&a, left->bytes + index, 8);
        memcpy(&b, right->bytes + index, 8);
        if (a != b) {
            a = __builtin_bswap64(a);
            b = __builtin_bswap64(b);
            *shared = index + __builtin_clzll(a ^ b) / 8;
            return a < b ? -1 : 1;
        }
    }
    if (index < shorter && shorter >= 8) {
        // The last bytes: the 8 that end at `shorter`, whose start was
        // already found equal, instead of a loop over each byte.
        uint64_t a, b;
        memcpy(&a, left->bytes + shorter - 8, 8);
        memcpy(&b, right->bytes + shorter - 8, 8);
        if (a != b) {
            a = __builtin_bswap64(a);
            b = __builtin_bswap64(b);
            *shared = shorter - 8 + __builtin_clzll(a ^ b) / 8;
            return a < b ? -1 : 1;
        }
        index = shorter;
    }
    for (; index < shorter; index++) {
        unsigned char a = (unsigned char)left->bytes[index];
        unsigned char b = (unsigned char)right->bytes[index];
        if (a != b) {
            *shared = index;
            return a < b ? -1 : 1;
        }
    }
    *shared = shorter;
    return left->length < right->length ? -1 : (left->length > right->length ? 1 : 0);
}

// The place of a node in the tree: the entries of the nearest smaller and
// larger keys above it (NULL while there is none), between which every key
// below it lies.
typedef struct KeyRange {
    const char *low;
    const char *high;
} KeyRange;

static const KeyRange whole_tree = {NULL, NULL};

static inline KeyRange below_left(KeyRange range, const char *entry) {
    return (KeyRange){range.low, entry};
}

static inline KeyRange below_right(KeyRange range, const char *entry) {
    return (KeyRange){entry, range.high};
}

// The skip of the node with `entry` at `range`: the start its two bounding
// keys share. Rotations and removals move nodes to a new range, where this
// gives them the skip a new node there would get; it reads both keys, unless
// the node's key has at most 8 bytes (always skip 0).
static inline uint16_t range_skip(const Map *map, const char *entry, KeyRange range) {
    if (!string_keys(map) || range.low == NULL || range.high == NULL ||
        (*(String *const *)entry)->length <= 8) {
        return 0;
    }
    int64_t shared;
    string_order_from(*(String *const *)range.low, *(String *const *)range.high, 0, &shared);
    return (uint16_t)(shared > KEY_SKIP_LIMIT ? KEY_SKIP_LIMIT : shared);
}

static inline void set_key_summary(const Map *map, MapNode *node) {
    if (string_keys(map)) {
        const String *key = *(String *const *)node->entry;
        if (key->length <= 8) {
            node->key_skip = 0;
        }
        node->key_word = string_word(key, node->key_skip);
        node->key_length = key->length > (int64_t)UINT32_MAX ? UINT32_MAX : (uint32_t)key->length;
    } else if (map->key_type->first != 0) {
        node->key_length = packed_key(map->key_type, node->entry, &node->key_word);
    }
}

// `compare_keys(map, probe->key, node->entry)`, keeping what the step
// tells about the key in `probe`.
static inline __attribute__((always_inline)) int64_t compare_to_node(const Map *map, KeyProbe *probe,
                                                                    const MapNode *node) {
    if (!string_keys(map)) {
        if (probe->packed && node->key_length == 1) {
            if (probe->word != node->key_word) {
                return probe->word < node->key_word ? -1 : 1;
            }
            if (map->key_type->whole != 0) {
                return 0;
            }
        }
        return compare_keys(map, probe->key, node->entry);
    }
    const String *text = *(String *const *)probe->key;
    if (text->length <= 8) {
        // The first 8 bytes are the whole key: compared with those of a
        // node they decide (with the lengths when equal), and there is
        // nothing to keep for later steps, as a node placed by this key
        // gets skip 0.
        if (node->key_skip != 0) {
            return string_order(text, *(String *const *)node->entry);
        }
        if (probe->word != node->key_word) {
            return probe->word < node->key_word ? -1 : 1;
        }
        int64_t length = (int64_t)node->key_length;
        return text->length < length ? -1 : (text->length > length ? 1 : 0);
    }
    int64_t known = probe->low < probe->high ? probe->low : probe->high;
    int64_t skip = (int64_t)node->key_skip;
    int64_t order;
    int64_t shared;
    if (skip <= known) {
        if (skip != probe->skip) {
            probe->skip = skip;
            probe->word = string_word(text, skip);
        }
        uint64_t word = probe->word;
        int64_t length = (int64_t)node->key_length;
        if (word != node->key_word) {
            order = word < node->key_word ? -1 : 1;
            shared = skip + __builtin_clzll(word ^ node->key_word) / 8;
            // Padding zeros are not bytes of the key.
            int64_t shorter = text->length < length ? text->length : length;
            if (shared > shorter) {
                shared = shorter;
            }
        } else if (text->length <= skip + 8 || length <= skip + 8) {
            // The two keys share their first `skip` bytes and the next
            // bytes up to the end of the shorter one, which is the start
            // of the other: the lengths decide.
            order = text->length < length ? -1 : (text->length > length ? 1 : 0);
            shared = text->length < length ? text->length : length;
        } else {
            order = string_order_from(text, *(String *const *)node->entry, skip + 8, &shared);
        }
    } else {
        order = string_order_from(text, *(String *const *)node->entry, known, &shared);
    }
    if (order < 0) {
        probe->high = shared;
    } else if (order > 0) {
        probe->low = shared;
    }
    return order;
}

// ----- Interned keys -----
//
// A string key compares equal to itself without reading its bytes
// (`string_order` checks the pointers first), so a lookup whose key is the
// very string stored in the map skips the byte compare at the node it
// finds; for long keys that compare reads the stored key, often a cache
// miss. The program's string literals are one constant each (the compiler
// shares equal literals), and the compiler hands the long ones (more than 8
// bytes: shorter keys never read their bytes, see `compare_to_node`) to
// `destrier_intern_literals` before the script starts. A map storing a new
// long key equal to one of them stores the literal instead, and replacing
// the value of a literal key keeps the literal, so `map.get("customer_name")`
// finds its node by pointer even when the map was built from parsed or
// computed text. Equal strings cannot be told apart, so the program sees no
// change. Only new keys pay for the check (a hash of the key, skipped when
// no literal has its length).
static const String **literal_table;
static uint64_t literal_mask;
// Bit n is set when some literal has n bytes (n < 63), bit 63 for longer.
static uint64_t literal_lengths;

static inline uint64_t length_bit(int64_t length) {
    return (uint64_t)1 << (length < 63 ? length : 63);
}

static inline uint64_t text_hash(const char *bytes, int64_t length) {
    // FNV-1a.
    uint64_t hash = 14695981039346656037ULL;
    for (int64_t index = 0; index < length; index++) {
        hash = (hash ^ (unsigned char)bytes[index]) * 1099511628211ULL;
    }
    return hash;
}

void destrier_intern_literals(const String **literals, int64_t count) {
    if (count == 0) {
        return;
    }
    uint64_t size = 16;
    while (size < (uint64_t)count * 2) {
        size *= 2;
    }
    const String **table = calloc(size, sizeof(String *));
    if (table == NULL) {
        out_of_memory();
    }
    for (int64_t index = 0; index < count; index++) {
        const String *literal = literals[index];
        uint64_t slot = text_hash(literal->bytes, literal->length) & (size - 1);
        while (table[slot] != NULL) {
            slot = (slot + 1) & (size - 1);
        }
        table[slot] = literal;
        literal_lengths |= length_bit(literal->length);
    }
    literal_mask = size - 1;
    literal_table = table;
}

// The literal with these bytes, or NULL.
static const String *find_literal(const char *bytes, int64_t length) {
    if (length <= 8 || (literal_lengths & length_bit(length)) == 0) {
        return NULL;
    }
    uint64_t slot = text_hash(bytes, length) & literal_mask;
    for (const String *literal; (literal = literal_table[slot]) != NULL;
         slot = (slot + 1) & literal_mask) {
        if (literal->length == length && memcmp(literal->bytes, bytes, (size_t)length) == 0) {
            return literal;
        }
    }
    return NULL;
}

// Swaps the owned string key at the start of `entry` for the equal literal,
// if there is one.
static inline void intern_key(const Map *map, char *entry) {
    if (literal_lengths == 0 || !string_keys(map)) {
        return;
    }
    String *key = *(String **)entry;
    if (key->length <= 8 || (literal_lengths & length_bit(key->length)) == 0 ||
        atomic_load_explicit(&key->header.count, memory_order_relaxed) < 0) {
        return;
    }
    const String *literal = find_literal(key->bytes, key->length);
    if (literal != NULL) {
        destrier_release(key);
        *(const String **)entry = literal;
    }
}

// A new entry replacing the one of `node`, with the same key: when the
// stored key is a literal (interned), it stays, and the new, equal key is
// released. Short keys are never interned, and are not read here.
static inline void keep_stored_key(const Map *map, char *entry, const MapNode *node) {
    if (!string_keys(map) || node->key_length <= 8) {
        return;
    }
    String *key = *(String **)entry;
    String *kept = *(String *const *)node->entry;
    if (key != kept && atomic_load_explicit(&kept->header.count, memory_order_relaxed) < 0) {
        *(String **)entry = kept;
        destrier_release(key);
    }
}

static inline MapNode *share(MapNode *node) {
    if (node != NULL) {
        destrier_retain(node);
    }
    return node;
}

// A node over two owned subtrees, with `skip` for its key summary (see
// `compare_to_node`). The entry is copied: retained when `retain`, else its
// references move in.
static MapNode *build(const Map *map, MapNode *left, MapNode *right, const char *entry,
                      bool retain, uint16_t skip) {
    int64_t size = entry_size(map->key_type, map->value_type);
    MapNode *node = destrier_allocate((int64_t)sizeof(MapNode) + size, map_node_drop);
    node->types = map->types;
    node->left = left;
    node->right = right;
    int64_t left_height = node_height(left);
    int64_t right_height = node_height(right);
    node->height = (int16_t)(1 + (left_height > right_height ? left_height : right_height));
    node->key_skip = skip;
    node->key_length = 0;
    memcpy(node->entry, entry, (size_t)size);
    set_key_summary(map, node);
    if (retain) {
        retain_entry(map->key_type, map->value_type, node->entry);
    }
    return node;
}

// `build`, rotating when one side is more than one level taller. `skip`
// belongs to the place of the node, at `range`: the node rotated up into it
// takes it, and nodes rotated down get the skip of their new range.
static MapNode *balance(const Map *map, MapNode *left, MapNode *right, const char *entry,
                        bool retain, uint16_t skip, KeyRange range) {
    int64_t left_height = node_height(left);
    int64_t right_height = node_height(right);
    if (left_height > right_height + 1) {
        MapNode *result;
        if (node_height(left->left) >= node_height(left->right)) {
            result = build(map, share(left->left),
                           build(map, share(left->right), right, entry, retain,
                                 range_skip(map, entry, below_right(range, left->entry))),
                           left->entry, true, skip);
        } else {
            MapNode *middle = left->right;
            result = build(map,
                           build(map, share(left->left), share(middle->left), left->entry, true,
                                 range_skip(map, left->entry, below_left(range, middle->entry))),
                           build(map, share(middle->right), right, entry, retain,
                                 range_skip(map, entry, below_right(range, middle->entry))),
                           middle->entry, true, skip);
        }
        destrier_release(left);
        return result;
    }
    if (right_height > left_height + 1) {
        MapNode *result;
        if (node_height(right->right) >= node_height(right->left)) {
            result = build(map,
                           build(map, left, share(right->left), entry, retain,
                                 range_skip(map, entry, below_left(range, right->entry))),
                           share(right->right), right->entry, true, skip);
        } else {
            MapNode *middle = right->left;
            result = build(map,
                           build(map, left, share(middle->left), entry, retain,
                                 range_skip(map, entry, below_left(range, middle->entry))),
                           build(map, share(middle->right), share(right->right), right->entry,
                                 true, range_skip(map, right->entry, below_right(range, middle->entry))),
                           middle->entry, true, skip);
        }
        destrier_release(right);
        return result;
    }
    return build(map, left, right, entry, retain, skip);
}

// The tree with an owned entry added or replacing the one with its key.
static MapNode *map_insert(const Map *map, MapNode *node, char *entry, KeyProbe *probe,
                           bool *added, KeyRange range) {
    if (node == NULL) {
        *added = true;
        intern_key(map, entry);
        return build(map, NULL, NULL, entry, false, probe_skip(probe));
    }
    int64_t order = compare_to_node(map, probe, node);
    if (order < 0) {
        return balance(map,
                       map_insert(map, node->left, entry, probe, added,
                                  below_left(range, node->entry)),
                       share(node->right), node->entry, true, node->key_skip, range);
    }
    if (order > 0) {
        return balance(map, share(node->left),
                       map_insert(map, node->right, entry, probe, added,
                                  below_right(range, node->entry)),
                       node->entry, true, node->key_skip, range);
    }
    *added = false;
    keep_stored_key(map, entry, node);
    return build(map, share(node->left), share(node->right), entry, false, node->key_skip);
}

// The tree without its smallest entry, which is copied (retained) to `out`.
static MapNode *map_remove_smallest(const Map *map, MapNode *node, char *out, KeyRange range) {
    if (node->left == NULL) {
        memcpy(out, node->entry, (size_t)entry_size(map->key_type, map->value_type));
        retain_entry(map->key_type, map->value_type, out);
        return share(node->right);
    }
    return balance(map, map_remove_smallest(map, node->left, out, below_left(range, node->entry)),
                   share(node->right), node->entry, true, node->key_skip, range);
}

// The tree without the entry for `key`, which must be in it.
static MapNode *map_remove(const Map *map, MapNode *node, KeyProbe *probe, KeyRange range) {
    int64_t order = compare_to_node(map, probe, node);
    if (order < 0) {
        return balance(map, map_remove(map, node->left, probe, below_left(range, node->entry)),
                       share(node->right), node->entry, true, node->key_skip, range);
    }
    if (order > 0) {
        return balance(map, share(node->left),
                       map_remove(map, node->right, probe, below_right(range, node->entry)),
                       node->entry, true, node->key_skip, range);
    }
    if (node->left == NULL) {
        return share(node->right);
    }
    if (node->right == NULL) {
        return share(node->left);
    }
    char entry[entry_size(map->key_type, map->value_type)];
    MapNode *right = map_remove_smallest(map, node->right, entry, below_right(range, node->entry));
    // The next key takes the removed key's place, and its range.
    return balance(map, share(node->left), right, entry, false, range_skip(map, entry, range), range);
}

static Map *map_with_root(const Map *map, MapNode *root, int64_t length) {
    Map *result = destrier_allocate((int64_t)sizeof(Map), map_drop);
    result->key_type = map->key_type;
    result->value_type = map->value_type;
    result->types = map->types;
    result->compare = map->compare;
    result->root = root;
    result->length = length;
    atomic_init(&result->stamp, fresh_stamp());
    return result;
}

// Empty maps that are never freed, one per kind of map, shared by every
// `Map()`: an empty map is never changed in place (only_holder is false for
// it), so a default `aria: Map<String, String> = Map()` allocates nothing.
// A kind whose slot another kind took gets maps of its own.
#define EMPTY_MAP_SLOTS 64
static _Atomic(Map *) empty_maps[EMPTY_MAP_SLOTS];

// An empty map. `value_type` is NULL for a set.
Map *destrier_map_new(const TypeInfo *key_type, const TypeInfo *value_type,
                    CompareFunction compare) {
    if (value_type == NULL) {
        value_type = &no_value;
    }
    size_t slot = (((uintptr_t)key_type >> 4) ^ ((uintptr_t)value_type >> 3) ^
                   ((uintptr_t)compare >> 2)) %
                  EMPTY_MAP_SLOTS;
    Map *shared = atomic_load_explicit(&empty_maps[slot], memory_order_acquire);
    if (shared != NULL) {
        if (shared->key_type == key_type && shared->value_type == value_type &&
            shared->compare == compare) {
            return shared;
        }
    } else {
        Map *made = object_malloc(sizeof(Map));
        if (made == NULL) {
            out_of_memory();
        }
        atomic_init(&made->header.count, -1);
        made->header.drop = map_drop;
        made->key_type = key_type;
        made->value_type = value_type;
        made->types = map_types(key_type, value_type);
        made->compare = compare;
        made->root = NULL;
        made->length = 0;
        atomic_init(&made->stamp, 0);
        Map *expected = NULL;
        if (atomic_compare_exchange_strong_explicit(&empty_maps[slot], &expected, made,
                                                    memory_order_acq_rel,
                                                    memory_order_acquire)) {
            return made;
        }
        object_free(made);
        if (expected->key_type == key_type && expected->value_type == value_type &&
            expected->compare == compare) {
            return expected;
        }
    }
    Map *map = destrier_allocate((int64_t)sizeof(Map), map_drop);
    map->key_type = key_type;
    map->value_type = value_type == NULL ? &no_value : value_type;
    map->types = map_types(map->key_type, map->value_type);
    map->compare = compare;
    map->root = NULL;
    map->length = 0;
    atomic_init(&map->stamp, fresh_stamp());
    return map;
}

int64_t destrier_map_length(Map *map) {
    return map->length;
}

// The node where this thread's last tracked lookup found its key, when only
// its parent held each node on the way (so the map could change it in place),
// with the map's stamp then: `map.with(key, f(map.get(key)))`, the usual way
// to update a value, then replaces the value in that node without going down
// the tree again (`replace_found`), as long as the map's stamp is the same.
static _Thread_local struct {
    const Map *map;
    uint64_t stamp;
    MapNode *node;
} last_found;

// Asks the memory for the nodes two steps below `node`: a lookup waits for
// one node at each step, and the children of `node` were asked for one step
// before, so their own children can be asked for now and the waits overlap.
// It reads both children, though, the one the lookup leaves too: in a small
// map, whose nodes stay in the cache, nothing is waited for and those reads
// are only extra work (a third of the time of six literal keys read again
// and again in a map of 2,000, a sixth for Int keys in one of 2,000). So
// lookups ask ahead only in maps of `FETCH_BELOW_FROM` keys or more; the two
// kinds of loop are separate functions or inlined copies, as one loop
// testing a flag at each step compiled to slower code for both.
#define FETCH_BELOW_FROM 4096

static inline __attribute__((always_inline)) void fetch_below(const MapNode *node) {
    const MapNode *left = node->left;
    const MapNode *right = node->right;
    if (left != NULL) {
        __builtin_prefetch(left->left);
        __builtin_prefetch(left->right);
    }
    if (right != NULL) {
        __builtin_prefetch(right->left);
        __builtin_prefetch(right->right);
    }
}

// Whether `node` is held by its parent only, for a tracked lookup: false
// once any node on the way is shared. Without `owned`, nothing is read.
static inline __attribute__((always_inline)) void note_holders(const MapNode *node,
                                                               bool *owned) {
    if (owned != NULL &&
        atomic_load_explicit(&node->header.count, memory_order_relaxed) != 1) {
        *owned = false;
    }
}

// `destrier_map_find` for string keys: `compare_to_node` with its steps
// kept in locals, as lookups are most of what maps do. With `owned`, it
// also notes whether each node on the way has one holder (`note_holders`).
// `fetch`, a constant at each use, asks ahead (`fetch_below`).
static inline __attribute__((always_inline)) const MapNode *
find_string_in(const MapNode *node, const String *text, bool *owned, bool fetch) {
    uint64_t word = string_word(text, 0);
    int64_t length = text->length;
    if (length <= 8) {
        while (node != NULL) {
            note_holders(node, owned);
            if (fetch) {
                fetch_below(node);
            }
            int64_t order;
            if (__builtin_expect(node->key_skip != 0, 0)) {
                order = string_order(text, *(String *const *)node->entry);
            } else if (word != node->key_word) {
                order = word < node->key_word ? -1 : 1;
            } else {
                int64_t other = (int64_t)node->key_length;
                order = length < other ? -1 : (length > other ? 1 : 0);
            }
            if (order == 0) {
                return node;
            }
            node = order < 0 ? node->left : node->right;
        }
        return NULL;
    }
    int64_t low = 0;
    int64_t high = 0;
    int64_t word_skip = 0;
    while (node != NULL) {
        note_holders(node, owned);
        if (fetch) {
            fetch_below(node);
        }
        int64_t known = low < high ? low : high;
        int64_t skip = (int64_t)node->key_skip;
        int64_t other = (int64_t)node->key_length;
        int64_t order;
        int64_t shared;
        if (__builtin_expect(skip <= known, 1)) {
            if (skip != word_skip) {
                word_skip = skip;
                word = string_word(text, skip);
            }
            uint64_t stored = node->key_word;
            if (word != stored) {
                order = word < stored ? -1 : 1;
                shared = skip + __builtin_clzll(word ^ stored) / 8;
                // Padding zeros are not bytes of either key.
                shared = shared < other ? shared : other;
                shared = shared < length ? shared : length;
            } else if (other <= skip + 8 || length <= skip + 8) {
                order = length < other ? -1 : (length > other ? 1 : 0);
                shared = length < other ? length : other;
            } else {
                order = string_order_from(text, *(String *const *)node->entry, skip + 8, &shared);
            }
        } else {
            order = string_order_from(text, *(String *const *)node->entry, known, &shared);
        }
        if (order == 0) {
            return node;
        }
        if (order < 0) {
            high = shared;
            node = node->left;
        } else {
            low = shared;
            node = node->right;
        }
    }
    return NULL;
}

// `destrier_map_find` for keys that are not strings (`owned` and `fetch` as
// in `find_string_in`).
static inline __attribute__((always_inline)) const MapNode *
find_other_in(const Map *map, const MapNode *node, const void *key, bool *owned, bool fetch) {
    KeyProbe probe = key_probe(map, key);
    while (node != NULL) {
        note_holders(node, owned);
        if (fetch) {
            fetch_below(node);
        }
        int64_t order = compare_to_node(map, &probe, node);
        if (order == 0) {
            return node;
        }
        node = order < 0 ? node->left : node->right;
    }
    return NULL;
}

// `find_string_in` for a plain lookup, in functions of their own (inlined in
// `destrier_map_find`, its loop compiled to slower code): without asking
// ahead for small maps, with it for big ones (`FETCH_BELOW_FROM`).
static __attribute__((noinline)) const MapNode *find_string_near(const MapNode *node,
                                                                 const String *text) {
    return find_string_in(node, text, NULL, false);
}

static __attribute__((noinline)) const MapNode *find_string_far(const MapNode *node,
                                                                const String *text) {
    return find_string_in(node, text, NULL, true);
}

// `find_other_in` for a plain lookup, the same way.
static __attribute__((noinline)) const MapNode *find_other_near(const Map *map, const void *key) {
    return find_other_in(map, map->root, key, NULL, false);
}

static __attribute__((noinline)) const MapNode *find_other_far(const Map *map, const void *key) {
    return find_other_in(map, map->root, key, NULL, true);
}

// The value slot for `key` (borrowed) inside the map, or NULL.
void *destrier_map_find(Map *map, void *key) {
    if (string_keys(map)) {
        const String *text = *(String *const *)key;
        const MapNode *found = map->length >= FETCH_BELOW_FROM ? find_string_far(map->root, text)
                                                               : find_string_near(map->root, text);
        return found == NULL ? NULL : (void *)(found->entry + value_offset(map->key_type));
    }
    const MapNode *found = map->length >= FETCH_BELOW_FROM ? find_other_far(map, key)
                                                           : find_other_near(map, key);
    return found == NULL ? NULL : (void *)(found->entry + value_offset(map->key_type));
}

// `destrier_map_find` that also keeps where it found the key, for a
// `with` of the same key right after it. The compiler calls it for a `get`
// inside the arguments of a `with` (`counts.with(key, (counts.get(key) ??
// 0) + 1)`). The lookup notes whether each node on the way has one holder,
// so the `with` can change the found node without going down again.
void *destrier_map_find_tracked(Map *map, void *key) {
    // Read before the counts: a map sharing its nodes after this read
    // changes the stamp, and one that did before it raised the counts
    // read below (see `restamp`).
    uint64_t stamp = atomic_load_explicit(&map->stamp, memory_order_acquire);
    bool owned = true;
    const MapNode *found;
    if (string_keys(map)) {
        const String *text = *(String *const *)key;
        found = map->length >= FETCH_BELOW_FROM ? find_string_in(map->root, text, &owned, true)
                                                : find_string_in(map->root, text, &owned, false);
    } else {
        found = map->length >= FETCH_BELOW_FROM
                    ? find_other_in(map, map->root, key, &owned, true)
                    : find_other_in(map, map->root, key, &owned, false);
    }
    if (found == NULL) {
        last_found.map = NULL;
        return NULL;
    }
    last_found.map = owned ? map : NULL;
    last_found.stamp = stamp;
    last_found.node = (MapNode *)found;
    return (void *)(found->entry + value_offset(map->key_type));
}

// The end of a tracked lookup generated for class keys (src/codegen/library.rs,
// `class_find_function`), which goes down the tree itself with the class's
// `compare` inlined: the value slot of `node` (NULL when not found), kept as
// `destrier_map_find_tracked` keeps it. `stamp` is the map's stamp read
// before the lookup, `owned` whether each node on the way had one holder.
void *destrier_map_found(Map *map, MapNode *node, uint64_t stamp, bool owned) {
    if (node == NULL) {
        last_found.map = NULL;
        return NULL;
    }
    last_found.map = owned ? map : NULL;
    last_found.stamp = stamp;
    last_found.node = node;
    return node->entry + value_offset(map->key_type);
}

// A copy with `key` set to `value`; both are owned and move in. `value` is
// ignored for a set.
Map *destrier_map_with(Map *map, void *key, void *value) {
    char entry[entry_size(map->key_type, map->value_type)];
    memcpy(entry, key, (size_t)map->key_type->size);
    if (map->value_type->size > 0) {
        memcpy(entry + value_offset(map->key_type), value, (size_t)map->value_type->size);
    }
    bool added = false;
    KeyProbe probe = key_probe(map, entry);
    MapNode *root = map_insert(map, map->root, entry, &probe, &added, whole_tree);
    if (map->root != NULL) {
        // Its nodes are now shared with the new map.
        restamp(map);
    }
    return map_with_root(map, root, map->length + (added ? 1 : 0));
}

// A copy without `key` (borrowed); the same map when it is not there.
Map *destrier_map_without(Map *map, void *key) {
    if (destrier_map_find(map, key) == NULL) {
        destrier_retain(map);
        return map;
    }
    KeyProbe probe = key_probe(map, key);
    MapNode *root = map_remove(map, map->root, &probe, whole_tree);
    // Its nodes are now shared with the new map.
    restamp(map);
    return map_with_root(map, root, map->length - 1);
}

// ----- Maps changed in place --------------------------------------------------
//
// A map that nothing else holds (its count is 1) can be changed in place:
// no other value can see it, so the program cannot tell (spec-questions item
// 77, like `List.append` in item 74). Going down from the root, each node on
// the path is used as it is when its count is 1 too, and copied otherwise
// (`own_node`), so a tree that shares nodes with another map is never
// changed under it. The compiler hands over the receiver's reference only
// when a binding reads it for the last time (src/codegen/reuse.rs).

static inline bool only_holder(const void *value) {
    return atomic_load_explicit(&((const Object *)value)->count, memory_order_acquire) == 1;
}

// An owned node that only its parent holds: the node itself, or a copy that
// takes over the reference.
static MapNode *own_node(const Map *map, MapNode *node) {
    if (only_holder(node)) {
        return node;
    }
    MapNode *copy =
        build(map, share(node->left), share(node->right), node->entry, true, node->key_skip);
    destrier_release(node);
    return copy;
}

static inline void set_height(MapNode *node) {
    int64_t left = node_height(node->left);
    int64_t right = node_height(node->right);
    node->height = (int16_t)(1 + (left > right ? left : right));
}

// Gives a node only its parent holds the skip of a new place (see
// `balance`). Keys of up to 8 bytes (and keys that are not strings, whose
// `key_length` is 0) keep skip 0.
static inline void move_skip(const Map *map, MapNode *node, uint16_t skip) {
    if (node->key_length > 8 && node->key_skip != skip) {
        node->key_skip = skip;
        set_key_summary(map, node);
    }
}

// `move_skip` to the skip of a new range.
static inline void move_range(const Map *map, MapNode *node, KeyRange range) {
    if (node->key_length > 8) {
        move_skip(map, node, range_skip(map, node->entry, range));
    }
}

// A node only its parent holds, at `range`, whose children changed,
// rotated in place when one side is more than one level taller.
static MapNode *rebalance_owned(const Map *map, MapNode *node, KeyRange range) {
    int64_t left_height = node_height(node->left);
    int64_t right_height = node_height(node->right);
    uint16_t skip = node->key_skip;
    if (left_height > right_height + 1) {
        MapNode *left = own_node(map, node->left);
        if (node_height(left->left) < node_height(left->right)) {
            MapNode *middle = own_node(map, left->right);
            left->right = middle->left;
            set_height(left);
            move_range(map, left, below_left(range, middle->entry));
            middle->left = left;
            left = middle;
        }
        node->left = left->right;
        set_height(node);
        move_range(map, node, below_right(range, left->entry));
        left->right = node;
        set_height(left);
        move_skip(map, left, skip);
        return left;
    }
    if (right_height > left_height + 1) {
        MapNode *right = own_node(map, node->right);
        if (node_height(right->right) < node_height(right->left)) {
            MapNode *middle = own_node(map, right->left);
            right->left = middle->right;
            set_height(right);
            move_range(map, right, below_right(range, middle->entry));
            middle->right = right;
            right = middle;
        }
        node->right = right->left;
        set_height(node);
        move_range(map, node, below_left(range, right->entry));
        right->left = node;
        set_height(right);
        move_skip(map, right, skip);
        return right;
    }
    set_height(node);
    return node;
}

// `map_insert` on an owned subtree that only its parent holds.
static MapNode *map_insert_owned(const Map *map, MapNode *node, char *entry, KeyProbe *probe,
                                 bool *added, KeyRange range) {
    if (node == NULL) {
        *added = true;
        intern_key(map, entry);
        return build(map, NULL, NULL, entry, false, probe_skip(probe));
    }
    node = own_node(map, node);
    int64_t order = compare_to_node(map, probe, node);
    if (order < 0) {
        node->left =
            map_insert_owned(map, node->left, entry, probe, added, below_left(range, node->entry));
    } else if (order > 0) {
        node->right = map_insert_owned(map, node->right, entry, probe, added,
                                       below_right(range, node->entry));
    } else {
        *added = false;
        keep_stored_key(map, entry, node);
        release_entry(map->key_type, map->value_type, node->entry);
        memcpy(node->entry, entry, (size_t)entry_size(map->key_type, map->value_type));
        return node;
    }
    // A replaced value leaves every height as it was: no need to read the
    // children of each node on the path again.
    return *added ? rebalance_owned(map, node, range) : node;
}

// The smallest entry moved out to `out`, and the subtree without it.
static MapNode *map_remove_smallest_owned(const Map *map, MapNode *node, char *out,
                                          KeyRange range) {
    node = own_node(map, node);
    if (node->left == NULL) {
        MapNode *right = node->right;
        memcpy(out, node->entry, (size_t)entry_size(map->key_type, map->value_type));
        node->right = NULL;
        // The entry moved out: free the node without releasing it.
        node->types = &no_types;
        destrier_release(node);
        return right;
    }
    node->left = map_remove_smallest_owned(map, node->left, out, below_left(range, node->entry));
    return rebalance_owned(map, node, range);
}

// `map_remove` on an owned subtree that only its parent holds.
static MapNode *map_remove_owned(const Map *map, MapNode *node, KeyProbe *probe, KeyRange range) {
    node = own_node(map, node);
    int64_t order = compare_to_node(map, probe, node);
    if (order < 0) {
        node->left = map_remove_owned(map, node->left, probe, below_left(range, node->entry));
        return rebalance_owned(map, node, range);
    }
    if (order > 0) {
        node->right = map_remove_owned(map, node->right, probe, below_right(range, node->entry));
        return rebalance_owned(map, node, range);
    }
    if (node->left == NULL || node->right == NULL) {
        MapNode *child = node->left == NULL ? node->right : node->left;
        node->left = NULL;
        node->right = NULL;
        destrier_release(node);
        return child;
    }
    release_entry(map->key_type, map->value_type, node->entry);
    // The next key moves into the entry; the rotations on the way back up
    // run after it did, so they read it as the bound of the right side.
    node->right =
        map_remove_smallest_owned(map, node->right, node->entry, below_right(range, node->entry));
    set_key_summary(map, node);
    return rebalance_owned(map, node, range);
}

// Replaces the entry of the key the thread's last tracked lookup found in
// `map` (which only the caller holds), when the map's stamp is the one that
// lookup read (nothing changed the tree or shared its nodes since, and the
// map is the same, not a new one at the same address) and the node's key is
// equal to the new key; false, changing nothing, otherwise.
static bool replace_found(Map *map, char *entry, const KeyProbe *probe) {
    if (last_found.map != map) {
        return false;
    }
    last_found.map = NULL;
    if (atomic_load_explicit(&map->stamp, memory_order_relaxed) != last_found.stamp) {
        return false;
    }
    MapNode *node = last_found.node;
    // A copy: what this step learns is not about the place the key's
    // insert goes down to.
    KeyProbe fresh = *probe;
    if (compare_to_node(map, &fresh, node) != 0) {
        return false;
    }
    keep_stored_key(map, entry, node);
    release_entry(map->key_type, map->value_type, node->entry);
    memcpy(node->entry, entry, (size_t)entry_size(map->key_type, map->value_type));
    return true;
}

// `destrier_map_with` that takes over the reference to `map`, and changes it
// in place when nothing else holds it.
Map *destrier_map_with_owned(Map *map, void *key, void *value) {
    if (!only_holder(map)) {
        Map *copy = destrier_map_with(map, key, value);
        destrier_release(map);
        return copy;
    }
    char entry[entry_size(map->key_type, map->value_type)];
    memcpy(entry, key, (size_t)map->key_type->size);
    if (map->value_type->size > 0) {
        memcpy(entry + value_offset(map->key_type), value, (size_t)map->value_type->size);
    }
    KeyProbe probe = key_probe(map, entry);
    if (!replace_found(map, entry, &probe)) {
        bool added = false;
        map->root = map_insert_owned(map, map->root, entry, &probe, &added, whole_tree);
        map->length += added ? 1 : 0;
    }
    restamp(map);
    return map;
}

// `destrier_map_without` that takes over the reference to `map`.
Map *destrier_map_without_owned(Map *map, void *key) {
    if (!only_holder(map) || destrier_map_find(map, key) == NULL) {
        Map *result = destrier_map_without(map, key);
        destrier_release(map);
        return result;
    }
    KeyProbe probe = key_probe(map, key);
    map->root = map_remove_owned(map, map->root, &probe, whole_tree);
    map->length--;
    restamp(map);
    return map;
}

static void collect_entries(const Map *map, const MapNode *node, List *list, bool keys) {
    if (node == NULL) {
        return;
    }
    collect_entries(map, node->left, list, keys);
    const TypeInfo *type = keys ? map->key_type : map->value_type;
    const char *source = keys ? node->entry : node->entry + value_offset(map->key_type);
    char *slot = list->data + list->length * type->size;
    memcpy(slot, source, (size_t)type->size);
    retain_element(type, slot);
    list->length++;
    collect_entries(map, node->right, list, keys);
}

// The keys (or values) in key order.
List *destrier_map_list(Map *map, int64_t keys) {
    const TypeInfo *type = keys ? map->key_type : map->value_type;
    List *list = destrier_list_new(type, map->length);
    list->length = 0;
    collect_entries(map, map->root, list, keys != 0);
    return list;
}

typedef void (*EntryBuilder)(void *key, void *value, void *out);

static void collect_pairs(const Map *map, const MapNode *node, List *list, EntryBuilder build) {
    while (node != NULL) {
        collect_pairs(map, node->left, list, build);
        char key[map->key_type->size > 0 ? map->key_type->size : 1];
        char value[map->value_type->size > 0 ? map->value_type->size : 1];
        memcpy(key, node->entry, (size_t)map->key_type->size);
        memcpy(value, node->entry + value_offset(map->key_type), (size_t)map->value_type->size);
        retain_entry(map->key_type, map->value_type, (char *)node->entry);
        build(key, value, list->data + list->length * list->element->size);
        list->length++;
        node = node->right;
    }
}

// The entries as pairs in key order, in one walk of the tree: `build` makes
// a pair from an owned key and value.
List *destrier_map_entries(Map *map, const TypeInfo *pair_type, EntryBuilder build) {
    List *list = destrier_list_new(pair_type, map->length);
    list->length = 0;
    collect_pairs(map, map->root, list, build);
    return list;
}

// ----- Walking a map in a loop ------------------------------------------------
//
// `for entry in map` walks the tree in key order without first making a list
// of its entries: the cursor holds the map (so its nodes stay alive) and the
// path still to visit (at most `MAP_PATH_LIMIT` nodes).

typedef struct MapCursor {
    Object header;
    Map *map;
    int64_t depth;
    const MapNode *path[MAP_PATH_LIMIT];
} MapCursor;

static void map_cursor_drop(Object *object) {
    destrier_release(((MapCursor *)object)->map);
}

static inline void cursor_descend(MapCursor *cursor, const MapNode *node) {
    while (node != NULL) {
        cursor->path[cursor->depth++] = node;
        node = node->left;
    }
}

// A cursor before the first entry of `map` (borrowed).
MapCursor *destrier_map_cursor(Map *map) {
    MapCursor *cursor = destrier_allocate((int64_t)sizeof(MapCursor), map_cursor_drop);
    destrier_retain(map);
    cursor->map = map;
    cursor->depth = 0;
    cursor_descend(cursor, map->root);
    return cursor;
}

// Whether each key of a map is a pointer to an object, not a number in it.
static inline bool map_holds_objects(const Map *map) {
    return map->key_type->size == (int64_t)sizeof(void *) &&
           map->key_type->retain == destrier_retain_slot;
}

// The next entry as a pair built into `out` (key and value retained for
// it), or false after the last one.
bool destrier_map_cursor_next(MapCursor *cursor, EntryBuilder build, void *out) {
    if (cursor->depth == 0) {
        return false;
    }
    const MapNode *node = cursor->path[--cursor->depth];
    cursor_descend(cursor, node->right);
    if (cursor->depth > 0) {
        // What the next steps read first: the node after this one, the start
        // of its right side, and its key, whose references are counted.
        const MapNode *next = cursor->path[cursor->depth - 1];
        __builtin_prefetch(next->right);
        if (map_holds_objects(cursor->map)) {
            __builtin_prefetch(*(void *const *)next->entry, 1);
        }
    }
    const Map *map = cursor->map;
    char key[map->key_type->size > 0 ? map->key_type->size : 1];
    char value[map->value_type->size > 0 ? map->value_type->size : 1];
    memcpy(key, node->entry, (size_t)map->key_type->size);
    memcpy(value, node->entry + value_offset(map->key_type), (size_t)map->value_type->size);
    retain_entry(map->key_type, map->value_type, (char *)node->entry);
    build(key, value, out);
    return true;
}

// The entries of a tree in key order, into `out` (pointers to the entries).
static void map_entry_pointers(const MapNode *node, char **out, int64_t *count) {
    if (node == NULL) {
        return;
    }
    map_entry_pointers(node->left, out, count);
    out[(*count)++] = (char *)node->entry;
    map_entry_pointers(node->right, out, count);
}

// `==` on two maps or sets (borrowed): the same keys, and equal values for
// the same key (`equal` is NULL for a set). Two maps sharing their tree are
// equal at once.
bool destrier_map_equal(Map *left, Map *right, EqualFunction equal) {
    if (left->length != right->length) {
        return false;
    }
    if (left->root == right->root) {
        return true;
    }
    char **entries = malloc(sizeof(char *) * (size_t)(2 * left->length + 1));
    int64_t left_count = 0;
    int64_t right_count = 0;
    map_entry_pointers(left->root, entries, &left_count);
    map_entry_pointers(right->root, entries + left->length, &right_count);
    bool same = true;
    int64_t offset = value_offset(left->key_type);
    for (int64_t index = 0; index < left->length && same; index++) {
        char *a = entries[index];
        char *b = entries[left->length + index];
        if (compare_keys(left, a, b) != 0) {
            same = false;
        } else if (equal != NULL && !equal(a + offset, b + offset)) {
            same = false;
        }
    }
    free(entries);
    return same;
}

// ----- Library: showing lists, maps and sets as text -------------------------

// Text for one borrowed item, generated by the compiler for each item type.
typedef String *(*TextFunction)(void *slot);

static void buffer_add_text(Buffer *buffer, String *text) {
    buffer_add(buffer, text->bytes, (size_t)text->length);
    destrier_release(text);
}

static String *buffer_finish(Buffer *buffer) {
    String *text = destrier_string_new(buffer->bytes == NULL ? "" : buffer->bytes,
                                     (int64_t)buffer->length);
    free(buffer->bytes);
    return text;
}

// A string as it is written in Destrier source: quoted, with escapes.
String *destrier_string_quote(String *string) {
    Buffer buffer = {0};
    buffer_add(&buffer, "\"", 1);
    for (int64_t index = 0; index < string->length; index++) {
        char character = string->bytes[index];
        switch (character) {
        case '"': buffer_add(&buffer, "\\\"", 2); break;
        case '\\': buffer_add(&buffer, "\\\\", 2); break;
        case '\n': buffer_add(&buffer, "\\n", 2); break;
        case '\t': buffer_add(&buffer, "\\t", 2); break;
        case '{': buffer_add(&buffer, "\\{", 2); break;
        default: buffer_add(&buffer, &character, 1); break;
        }
    }
    buffer_add(&buffer, "\"", 1);
    return buffer_finish(&buffer);
}

// `[1, 2, 3]`.
String *destrier_list_text(List *list, TextFunction item_text) {
    Buffer buffer = {0};
    buffer_add(&buffer, "[", 1);
    for (int64_t index = 0; index < list->length; index++) {
        if (index > 0) {
            buffer_add(&buffer, ", ", 2);
        }
        buffer_add_text(&buffer, item_text(list->data + index * list->element->size));
    }
    buffer_add(&buffer, "]", 1);
    return buffer_finish(&buffer);
}

static void map_text_entries(const Map *map, const MapNode *node, Buffer *buffer, bool *first,
                             TextFunction key_text, TextFunction value_text) {
    if (node == NULL) {
        return;
    }
    map_text_entries(map, node->left, buffer, first, key_text, value_text);
    if (!*first) {
        buffer_add(buffer, ", ", 2);
    }
    *first = false;
    buffer_add_text(buffer, key_text((void *)node->entry));
    if (value_text != NULL) {
        buffer_add(buffer, " -> ", 4);
        buffer_add_text(buffer,
                        value_text((void *)(node->entry + value_offset(map->key_type))));
    }
    map_text_entries(map, node->right, buffer, first, key_text, value_text);
}

// `Map("a" -> 1, "b" -> 2)`, or `Set(1, 2)` without a value function.
String *destrier_map_text(Map *map, TextFunction key_text, TextFunction value_text) {
    Buffer buffer = {0};
    if (value_text != NULL) {
        buffer_add(&buffer, "Map(", 4);
    } else {
        buffer_add(&buffer, "Set(", 4);
    }
    bool first = true;
    map_text_entries(map, map->root, &buffer, &first, key_text, value_text);
    buffer_add(&buffer, ")", 1);
    return buffer_finish(&buffer);
}

static Map *insert_all(Map *map, const MapNode *node) {
    if (node == NULL) {
        return map;
    }
    map = insert_all(map, node->left);
    char entry[entry_size(map->key_type, map->value_type)];
    memcpy(entry, node->entry, sizeof entry);
    retain_entry(map->key_type, map->value_type, entry);
    map = destrier_map_with_owned(map, entry, entry + value_offset(map->key_type));
    return insert_all(map, node->right);
}

// `map` with every entry of `other`, whose values win.
Map *destrier_map_with_all(Map *map, Map *other) {
    destrier_retain(map);
    return insert_all(map, other->root);
}

static Map *keep_entries(Map *map, const Map *source, const MapNode *node, Map *other,
                         bool in_other) {
    if (node == NULL) {
        return map;
    }
    map = keep_entries(map, source, node->left, other, in_other);
    if ((destrier_map_find(other, (void *)node->entry) != NULL) == in_other) {
        char entry[entry_size(source->key_type, source->value_type)];
        memcpy(entry, node->entry, sizeof entry);
        retain_entry(source->key_type, source->value_type, entry);
        map = destrier_map_with_owned(map, entry, entry + value_offset(source->key_type));
    }
    return keep_entries(map, source, node->right, other, in_other);
}

// The entries of `map` whose keys are (`in_other`) or are not in `other`.
Map *destrier_map_filter_keys(Map *map, Map *other, int64_t in_other) {
    Map *empty = destrier_map_new(map->key_type, map->value_type, map->compare);
    return keep_entries(empty, map, map->root, other, in_other != 0);
}

typedef void (*PairBuilder)(void *first, void *second, void *out);
typedef void (*PairSplitter)(void *pair, void *key, void *value);

// Pairs of the items at the same positions, as long as the shorter list.
List *destrier_list_zip(List *first, List *second, const TypeInfo *pair_type, PairBuilder build) {
    int64_t length = first->length < second->length ? first->length : second->length;
    List *pairs = destrier_list_new(pair_type, length);
    for (int64_t index = 0; index < length; index++) {
        char left[first->element->size > 0 ? first->element->size : 1];
        char right[second->element->size > 0 ? second->element->size : 1];
        memcpy(left, element_at(first, index), (size_t)first->element->size);
        memcpy(right, element_at(second, index), (size_t)second->element->size);
        retain_element(first->element, left);
        retain_element(second->element, right);
        build(left, right, pairs->data + index * pair_type->size);
    }
    return pairs;
}

// A list filled item by item, for a `for` expression consumed at once by
// `.to_list()` whose body may leave the function. The builder is an object
// like any other, so leaving early releases it and the items so far.
typedef struct ListBuilder {
    Object header;
    List *list;
    int64_t capacity;
} ListBuilder;

static void list_builder_drop(Object *object) {
    ListBuilder *builder = (ListBuilder *)object;
    if (builder->list != NULL) {
        destrier_release(builder->list);
    }
}

ListBuilder *destrier_list_builder_new(const TypeInfo *element) {
    ListBuilder *builder = destrier_allocate((int64_t)sizeof(ListBuilder), list_builder_drop);
    builder->capacity = 8;
    builder->list = destrier_list_new(element, builder->capacity);
    builder->list->length = 0;
    return builder;
}

// Adds an owned item.
void destrier_list_builder_add(ListBuilder *builder, void *item) {
    List *list = builder->list;
    int64_t size = list->element->size;
    if (list->length == builder->capacity) {
        builder->capacity *= 2;
        List *larger = destrier_list_new(list->element, builder->capacity);
        memcpy(larger->data, list->data, (size_t)(list->length * size));
        larger->length = list->length;
        // The items moved: the old list must not release them.
        list->length = 0;
        destrier_release(list);
        builder->list = larger;
        list = larger;
    }
    memcpy(list->data + list->length * size, item, (size_t)size);
    list->length++;
}

// The list so far, owned by the caller; the builder is left empty.
List *destrier_list_builder_finish(ListBuilder *builder) {
    List *list = builder->list;
    builder->list = NULL;
    return list;
}

// Each item with its position, as pairs built by `build` from an `Int` and
// the item.
List *destrier_list_with_index(List *list, const TypeInfo *pair_type, PairBuilder build) {
    List *pairs = destrier_list_new(pair_type, list->length);
    for (int64_t index = 0; index < list->length; index++) {
        int64_t position = small_word(index);
        char item[list->element->size > 0 ? list->element->size : 1];
        memcpy(item, element_at(list, index), (size_t)list->element->size);
        retain_element(list->element, item);
        build(&position, item, pairs->data + index * pair_type->size);
    }
    return pairs;
}

// The items that are there: `take` reads one item of `list`, and when it is
// present (or a success) stores its value, retained, at `out` and gives 1.
// With `stop_at_failure`, the first item that is not there ends the walk:
// its position is stored at `failed` and NULL comes back.
typedef int64_t (*ItemTaker)(void *item, void *out);

List *destrier_list_present(List *list, const TypeInfo *value_type, ItemTaker take,
                          int64_t stop_at_failure, int64_t *failed) {
    List *kept = destrier_list_new(value_type, list->length);
    kept->length = 0;
    for (int64_t index = 0; index < list->length; index++) {
        if (take(element_at(list, index), kept->data + kept->length * value_type->size)) {
            kept->length++;
        } else if (stop_at_failure) {
            *failed = index;
            destrier_release(&kept->header);
            return NULL;
        }
    }
    return kept;
}

// Adds every item of a list to `map` (owned): pairs split into key and value
// by `split`, or, for a set, the items themselves (`split` then turns each
// into the set's type, or is NULL when they have it).
Map *destrier_map_from_list(Map *map, List *list, PairSplitter split) {
    for (int64_t index = 0; index < list->length; index++) {
        char *slot = element_at(list, index);
        if (split != NULL) {
            char key[map->key_type->size];
            char value[map->value_type != NULL && map->value_type->size > 0 ? map->value_type->size : 1];
            split(slot, key, value);
            map = destrier_map_with_owned(map, key, value);
        } else {
            char item[map->key_type->size];
            memcpy(item, slot, (size_t)map->key_type->size);
            retain_element(map->key_type, item);
            map = destrier_map_with_owned(map, item, NULL);
        }
    }
    return map;
}

// `list.group_by(key)`: adds each item to the list of its key in `map` (owned
// and empty). Nothing else holds the map, so the lists in it grow in place.
Map *destrier_list_group_by(List *list, Closure *function, Adapter1 adapter, Map *map) {
    const TypeInfo *element = list->element;
    for (int64_t index = 0; index < list->length; index++) {
        char item[element->size > 0 ? element->size : 1];
        memcpy(item, element_at(list, index), (size_t)element->size);
        // One reference for the function, one for the group.
        retain_element(element, item);
        char key[map->key_type->size > 0 ? map->key_type->size : 1];
        adapter(function, item, key);
        retain_element(element, item);
        List **group = destrier_map_find(map, key);
        if (group != NULL) {
            *group = destrier_list_append_owned(*group, item);
            if (map->key_type->release != NULL) {
                map->key_type->release(key);
            }
        } else {
            List *first = destrier_list_new(element, 1);
            memcpy(first->data, item, (size_t)element->size);
            map = destrier_map_with_owned(map, key, &first);
        }
    }
    return map;
}

// Adds `keys[i] -> values[i]` to `map` (owned) for each index; the lists
// are borrowed. Used to copy a map into one whose values have another type
// (a map of `Cat` joined with a map of `Dog`).
Map *destrier_map_from_lists(Map *map, List *keys, List *values) {
    for (int64_t index = 0; index < keys->length; index++) {
        char key[map->key_type->size];
        char value[map->value_type->size > 0 ? map->value_type->size : 1];
        memcpy(key, element_at(keys, index), (size_t)map->key_type->size);
        retain_element(map->key_type, key);
        if (map->value_type->size > 0) {
            memcpy(value, element_at(values, index), (size_t)map->value_type->size);
            retain_element(map->value_type, value);
        }
        map = destrier_map_with_owned(map, key, value);
    }
    return map;
}

// Keys of a map: Bool compares false before true.
int64_t destrier_compare_bool(void *left, void *right) {
    bool a = *(bool *)left;
    bool b = *(bool *)right;
    return (int64_t)a - (int64_t)b;
}

// ----- Generators ------------------------------------------------------------
//
// A generator describes a lazy sequence and can be consumed any number of
// times. Consuming it starts an iterator, which holds the position.

typedef struct Iterator {
    Object header;
    // Stores the next value (owned) in `out` and returns true, or returns
    // false at the end.
    bool (*next)(struct Iterator *iterator, void *out);
} Iterator;

typedef struct BlockProfile BlockProfile;

typedef struct Generator {
    Object header;
    Iterator *(*start)(struct Generator *generator);
    const TypeInfo *element;
    // Producing the values runs no effects, so they may be computed ahead,
    // in parallel batches.
    bool pure;
} Generator;

Iterator *destrier_generator_start(Generator *generator) {
    return generator->start(generator);
}

// Set while starting a generator for a loop that may stop early: mapped
// values are then computed one at a time, when the loop asks for them,
// never ahead (an item after the one where the loop stops could recurse
// forever).
static _Thread_local bool start_in_order;

Iterator *destrier_generator_start_in_order(Generator *generator) {
    bool saved = start_in_order;
    start_in_order = true;
    Iterator *iterator = generator->start(generator);
    start_in_order = saved;
    return iterator;
}

bool destrier_iterator_next(Iterator *iterator, void *out) {
    return iterator->next(iterator, out);
}

// Ranges: start..end, or start..=end when inclusive.

typedef struct Range {
    Generator generator;
    int64_t start;  // Int words
    int64_t end;
    bool inclusive;
} Range;

typedef struct RangeIterator {
    Iterator iterator;
    int64_t current;  // Int words, owned
    int64_t end;
    bool inclusive;
    bool done;
} RangeIterator;

static bool range_next(Iterator *iterator, void *out) {
    RangeIterator *range = (RangeIterator *)iterator;
    if (range->done) {
        return false;
    }
    int64_t order = destrier_int_compare(range->current, range->end);
    if (range->inclusive ? order > 0 : order >= 0) {
        range->done = true;
        return false;
    }
    int64_t current = range->current;
    // Small steps stay in generated-code territory: one add on the word.
    if (is_small(current) && current < small_word(SMALL_MAX)) {
        range->current = current + 2;
    } else {
        // The old word goes to the caller, who now owns it.
        range->current = destrier_int_add(current, small_word(1));
    }
    *(int64_t *)out = current;
    return true;
}

static void range_iterator_drop(Object *object) {
    RangeIterator *range = (RangeIterator *)object;
    destrier_int_release(range->current);
    destrier_int_release(range->end);
}

static Iterator *range_start(Generator *generator) {
    Range *range = (Range *)generator;
    RangeIterator *iterator = destrier_allocate(sizeof(RangeIterator), range_iterator_drop);
    iterator->iterator.next = range_next;
    iterator->current = range->start;
    iterator->end = range->end;
    destrier_int_retain(range->start);
    destrier_int_retain(range->end);
    iterator->inclusive = range->inclusive;
    iterator->done = false;
    return &iterator->iterator;
}

static const TypeInfo int_type = {sizeof(int64_t), destrier_retain_int_slot,
                                  destrier_release_int_slot};

static void range_drop(Object *object) {
    Range *range = (Range *)object;
    destrier_int_release(range->start);
    destrier_int_release(range->end);
}

// Borrows `start` and `end`.
Generator *destrier_range(int64_t start, int64_t end, int64_t inclusive) {
    destrier_int_retain(start);
    destrier_int_retain(end);
    Range *range = destrier_allocate(sizeof(Range), range_drop);
    range->generator.start = range_start;
    range->generator.element = &int_type;
    range->generator.pure = true;
    range->start = start;
    range->end = end;
    range->inclusive = inclusive != 0;
    return &range->generator;
}

// A list read as a generator, for `for` expressions over lists.

typedef struct ListGenerator {
    Generator generator;
    List *list;
} ListGenerator;

typedef struct ListIterator {
    Iterator iterator;
    List *list;
    int64_t index;
} ListIterator;

static void list_generator_drop(Object *object) {
    destrier_release(((ListGenerator *)object)->list);
}

static void list_iterator_drop(Object *object) {
    destrier_release(((ListIterator *)object)->list);
}

static bool list_next(Iterator *iterator, void *out) {
    ListIterator *items = (ListIterator *)iterator;
    if (items->index >= items->list->length) {
        return false;
    }
    const TypeInfo *element = items->list->element;
    char *slot = items->list->data + items->index * element->size;
    memcpy(out, slot, (size_t)element->size);
    if (element->retain != NULL) {
        element->retain(out);
    }
    items->index++;
    return true;
}

static Iterator *list_start(Generator *generator) {
    ListGenerator *source = (ListGenerator *)generator;
    ListIterator *iterator = destrier_allocate(sizeof(ListIterator), list_iterator_drop);
    iterator->iterator.next = list_next;
    destrier_retain(source->list);
    iterator->list = source->list;
    iterator->index = 0;
    return &iterator->iterator;
}

Generator *destrier_list_generator(List *list) {
    ListGenerator *generator = destrier_allocate(sizeof(ListGenerator), list_generator_drop);
    generator->generator.start = list_start;
    generator->generator.element = list->element;
    generator->generator.pure = true;
    destrier_retain(list);
    generator->list = list;
    return &generator->generator;
}

// `map` and `filter` on a generator, and `for` expressions, which map their
// body over the source.

typedef struct Mapped {
    Generator generator;
    Generator *source;
    Closure *function;
    void *adapter;
    // Set when the function is pure: how long calls take, for the pool.
    BlockProfile *profile;
    // Set for a named function: its calls as one loop (see `Bulk`).
    Bulk bulk;
} Mapped;

static Iterator *batch_start(Generator *generator, bool filter);

typedef struct MappedIterator {
    Iterator iterator;
    Iterator *source;
    const TypeInfo *source_element;
    Closure *function;
    void *adapter;
} MappedIterator;

static void mapped_drop(Object *object) {
    Mapped *mapped = (Mapped *)object;
    destrier_release(mapped->source);
    destrier_release(mapped->function);
}

static void mapped_iterator_drop(Object *object) {
    MappedIterator *mapped = (MappedIterator *)object;
    destrier_release(mapped->source);
    destrier_release(mapped->function);
}

static bool map_next(Iterator *iterator, void *out) {
    MappedIterator *mapped = (MappedIterator *)iterator;
    char item[mapped->source_element->size];
    if (!mapped->source->next(mapped->source, item)) {
        return false;
    }
    ((Adapter1)mapped->adapter)(mapped->function, item, out);
    return true;
}

static bool filter_next(Iterator *iterator, void *out) {
    MappedIterator *mapped = (MappedIterator *)iterator;
    const TypeInfo *element = mapped->source_element;
    for (;;) {
        char item[element->size];
        if (!mapped->source->next(mapped->source, item)) {
            return false;
        }
        char argument[element->size];
        memcpy(argument, item, (size_t)element->size);
        if (element->retain != NULL) {
            element->retain(argument);
        }
        bool keep = false;
        ((Adapter1)mapped->adapter)(mapped->function, argument, &keep);
        if (keep) {
            memcpy(out, item, (size_t)element->size);
            return true;
        }
        if (element->release != NULL) {
            element->release(item);
        }
    }
}

static Iterator *mapped_start_with(Generator *generator, bool (*next)(Iterator *, void *)) {
    Mapped *mapped = (Mapped *)generator;
    MappedIterator *iterator = destrier_allocate(sizeof(MappedIterator), mapped_iterator_drop);
    iterator->iterator.next = next;
    iterator->source = mapped->source->start(mapped->source);
    iterator->source_element = mapped->source->element;
    destrier_retain(mapped->function);
    iterator->function = mapped->function;
    iterator->adapter = mapped->adapter;
    return &iterator->iterator;
}

static Iterator *map_start(Generator *generator) {
    if (generator->pure && !start_in_order) {
        return batch_start(generator, false);
    }
    return mapped_start_with(generator, map_next);
}

static Iterator *filter_start(Generator *generator) {
    if (generator->pure && !start_in_order) {
        return batch_start(generator, true);
    }
    return mapped_start_with(generator, filter_next);
}

static Generator *mapped_new(Generator *source, Closure *function, void *adapter,
                             const TypeInfo *element, Iterator *(*start)(Generator *),
                             BlockProfile *profile) {
    Mapped *mapped = destrier_allocate(sizeof(Mapped), mapped_drop);
    mapped->generator.start = start;
    mapped->generator.element = element;
    mapped->generator.pure = profile != NULL && source->pure;
    mapped->profile = profile;
    destrier_retain(source);
    mapped->source = source;
    destrier_retain(function);
    mapped->function = function;
    mapped->adapter = adapter;
    mapped->bulk = NULL;
    return &mapped->generator;
}

// `profile` is NULL unless the compiler knows the function is pure.
Generator *destrier_generator_map(Generator *source, Closure *function, Adapter1 adapter,
                                 const TypeInfo *result, BlockProfile *profile) {
    return mapped_new(source, function, (void *)adapter, result, map_start, profile);
}

// `map` over a named function, whose calls the compiler gave as one loop.
Generator *destrier_generator_map_bulk(Generator *source, Closure *function, Adapter1 adapter,
                                      const TypeInfo *result, BlockProfile *profile, Bulk bulk) {
    Generator *generator =
        mapped_new(source, function, (void *)adapter, result, map_start, profile);
    ((Mapped *)generator)->bulk = bulk;
    return generator;
}

Generator *destrier_generator_filter(Generator *source, Closure *function, Adapter1 adapter,
                                    BlockProfile *profile) {
    return mapped_new(source, function, (void *)adapter, source->element, filter_start, profile);
}

static List *mapped_range_to_list(Mapped *mapped, int64_t first, int64_t count);

// The first value and the number of values of a range of small Ints.
static bool range_count(Generator *generator, int64_t *first, int64_t *count) {
    if (generator->start != range_start) {
        return false;
    }
    Range *range = (Range *)generator;
    if (!is_small(range->start) || !is_small(range->end)) {
        return false;
    }
    int64_t start = small_value(range->start);
    int64_t end = small_value(range->end) + (range->inclusive ? 1 : 0);
    *first = start;
    *count = end > start ? end - start : 0;
    return true;
}

List *destrier_generator_to_list(Generator *generator) {
    const TypeInfo *element = generator->element;
    // A pure function over a range, `(0..n).map(f)` or `for i in 0..n {...}`:
    // the length is known, so the calls write their results into the list
    // itself, in batches, instead of one by one through an iterator into a
    // list that grows.
    int64_t first, count;
    if (generator->start == map_start && generator->pure && !start_in_order &&
        ((Mapped *)generator)->profile != NULL &&
        range_count(((Mapped *)generator)->source, &first, &count) && count > 0 &&
        count <= ((int64_t)1 << 40) / element->size) {
        return mapped_range_to_list((Mapped *)generator, first, count);
    }
    int64_t capacity = 8;
    List *list = destrier_list_new(element, capacity);
    list->length = 0;
    Iterator *iterator = generator->start(generator);
    for (;;) {
        if (list->length == capacity) {
            capacity *= 2;
            list = object_resize(list, sizeof(List) + (size_t)(capacity * element->size));
        }
        if (!iterator->next(iterator, list->data + list->length * element->size)) {
            break;
        }
        list->length++;
    }
    destrier_release(iterator);
    return list;
}

// `destrier_map_from_list`, with the items of a generator, one at a time.
Map *destrier_map_from_generator(Map *map, Generator *generator, PairSplitter split) {
    const TypeInfo *element = generator->element;
    Iterator *iterator = generator->start(generator);
    char item[element->size > 0 ? element->size : 1];
    while (iterator->next(iterator, item)) {
        if (split != NULL) {
            char key[map->key_type->size];
            char value[map->value_type != NULL && map->value_type->size > 0 ? map->value_type->size : 1];
            split(item, key, value);
            map = destrier_map_with_owned(map, key, value);
            if (element->release != NULL) {
                element->release(item);
            }
        } else {
            map = destrier_map_with_owned(map, item, NULL);
        }
    }
    destrier_release(iterator);
    return map;
}

void destrier_generator_fold(Generator *generator, void *total, Closure *function, Adapter2 adapter,
                            const TypeInfo *total_type) {
    Iterator *iterator = generator->start(generator);
    for (;;) {
        char item[generator->element->size];
        if (!iterator->next(iterator, item)) {
            break;
        }
        char next[total_type->size];
        adapter(function, total, item, next);
        memcpy(total, next, (size_t)total_type->size);
    }
    destrier_release(iterator);
}

// `any`, `all`, `find` and `count` of a generator. Mode 0 (`find`) moves the
// first item that passes to `found` and gives 1, or 0 without one; 1 (`any`)
// and 2 (`all`) give the answer; 3 counts. The first three take the items one
// at a time, so that none after the answer is computed.
int64_t destrier_generator_search(Generator *generator, Closure *function, Adapter1 adapter,
                                  int64_t mode, void *found) {
    const TypeInfo *element = generator->element;
    Iterator *iterator =
        mode == 3 ? generator->start(generator) : destrier_generator_start_in_order(generator);
    int64_t result = mode == 2;
    char item[element->size], argument[element->size];
    while (iterator->next(iterator, item)) {
        memcpy(argument, item, (size_t)element->size);
        if (mode == 0) {
            retain_element(element, argument);
        }
        bool passed = false;
        adapter(function, argument, &passed);
        if (mode == 3) {
            result += passed;
        } else if (mode == 0) {
            if (passed) {
                memcpy(found, item, (size_t)element->size);
                result = 1;
                break;
            }
            if (element->release != NULL) {
                element->release(item);
            }
        } else if (passed == (mode == 1)) {
            result = mode == 1;
            break;
        }
    }
    destrier_release(iterator);
    return result;
}

// One side of `zip`: a list, or a generator being read.
typedef struct {
    List *list;
    Iterator *iterator;
    const TypeInfo *element;
} ZipSide;

static ZipSide zip_side(void *source, int64_t lazy) {
    if (lazy) {
        Generator *generator = source;
        return (ZipSide){NULL, destrier_generator_start_in_order(generator), generator->element};
    }
    List *list = source;
    return (ZipSide){list, NULL, list->element};
}

// Stores the item at `index` (owned) in `out`, or gives false at the end.
static bool zip_next(ZipSide *side, int64_t index, void *out) {
    if (side->iterator != NULL) {
        return side->iterator->next(side->iterator, out);
    }
    if (index >= side->list->length) {
        return false;
    }
    memcpy(out, element_at(side->list, index), (size_t)side->element->size);
    retain_element(side->element, out);
    return true;
}

// `first.zip(second)`: a pair of the items at each position, as many as the
// shorter one has. Generators are read one item at a time, in order, so that
// one without an end can be beside a list.
List *destrier_zip(void *first, int64_t first_lazy, void *second, int64_t second_lazy,
                   const TypeInfo *pair_type, PairBuilder build) {
    ZipSide left = zip_side(first, first_lazy);
    ZipSide right = zip_side(second, second_lazy);
    // A list says how many there can be, and is asked first.
    int64_t most = INT64_MAX;
    if (!first_lazy) {
        most = left.list->length;
    }
    if (!second_lazy && right.list->length < most) {
        most = right.list->length;
    }
    int64_t room = most == INT64_MAX ? 16 : most;
    char *pairs = allocate_bytes((size_t)((room > 0 ? room : 1) * pair_type->size));
    char one[left.element->size > 0 ? left.element->size : 1];
    char other[right.element->size > 0 ? right.element->size : 1];
    int64_t count = 0;
    while (count < most && zip_next(&left, count, one)) {
        if (!zip_next(&right, count, other)) {
            if (left.element->release != NULL) {
                left.element->release(one);
            }
            break;
        }
        if (count == room) {
            room *= 2;
            char *larger = allocate_bytes((size_t)(room * pair_type->size));
            memcpy(larger, pairs, (size_t)(count * pair_type->size));
            free(pairs);
            pairs = larger;
        }
        build(one, other, pairs + count * pair_type->size);
        count++;
    }
    if (left.iterator != NULL) {
        destrier_release(left.iterator);
    }
    if (right.iterator != NULL) {
        destrier_release(right.iterator);
    }
    List *zipped = destrier_list_new(pair_type, count);
    memcpy(zipped->data, pairs, (size_t)(count * pair_type->size));
    free(pairs);
    return zipped;
}

// ----- Library: streamed HTTP answers ----------------------------------------

// `http.stream`: the request runs on a thread of its own, which hands the
// body over as it comes. The generator it gives holds the transfer: its
// items are the body's pieces, each one byte telling what it is ('d' for
// bytes of the body, 'e' for why the transfer broke) and then the bytes.
// Dropping the generator, read or not, stops the transfer.

// A piece: its tag, then its bytes.
static String *http_piece(char tag, const char *bytes, size_t length) {
    char *joined = allocate_bytes(length + 1);
    joined[0] = tag;
    if (length > 0) {
        memcpy(joined + 1, bytes, length);
    }
    String *piece = destrier_string_new(joined, (int64_t)(length + 1));
    free(joined);
    return piece;
}

#ifndef DESTRIER_WEB

enum {
    CURL_NOPROGRESS = 43,
    CURL_LOW_SPEED_LIMIT = 19,
    CURL_LOW_SPEED_TIME = 20,
    CURL_CONNECTTIMEOUT_MS = 156,
    CURL_XFERINFOFUNCTION = 20219,
    CURL_XFERINFODATA = 10057,
};

// How much of the body may wait for the program before the transfer waits.
#define HTTP_STREAM_AHEAD (1 << 20)

typedef struct HttpShared {
    pthread_mutex_t lock;
    pthread_cond_t changed;
    // The thread and the generator: the last one to let go frees it.
    int users;
    Buffer head;
    bool head_done;
    long status;
    Buffer data;
    bool finished;
    bool cancelled;
    bool failure_told;
    int code;
    char problem[256];
    // The request, as plain copies: the thread makes its own strings.
    char *method, *url, *headers, *body;
    int64_t body_length;
    int64_t milliseconds;
} HttpShared;

typedef struct HttpStream {
    Generator generator;
    HttpShared *shared;
    bool started;
} HttpStream;

typedef struct HttpStreamIterator {
    Iterator iterator;
    HttpStream *stream;
} HttpStreamIterator;

static void http_shared_leave(HttpShared *shared) {
    pthread_mutex_lock(&shared->lock);
    int left = --shared->users;
    pthread_mutex_unlock(&shared->lock);
    if (left > 0) {
        return;
    }
    free(shared->head.bytes);
    free(shared->data.bytes);
    free(shared->method);
    free(shared->url);
    free(shared->headers);
    free(shared->body);
    pthread_mutex_destroy(&shared->lock);
    pthread_cond_destroy(&shared->changed);
    free(shared);
}

// A header line of the answer. The empty line after the last header of the
// final answer (not one followed to another URL, nor 100 Continue) makes
// the head known.
static size_t http_stream_header(char *bytes, size_t size, size_t count, void *data) {
    HttpShared *shared = data;
    size_t length = size * count;
    size_t kept = length;
    while (kept > 0 && (bytes[kept - 1] == '\n' || bytes[kept - 1] == '\r')) {
        kept--;
    }
    pthread_mutex_lock(&shared->lock);
    if (length >= 5 && memcmp(bytes, "HTTP/", 5) == 0) {
        shared->head.length = 0;
        long status = 0;
        const char *space = memchr(bytes, ' ', length);
        if (space != NULL) {
            status = strtol(space + 1, NULL, 10);
        }
        shared->status = status;
    }
    if (kept > 0) {
        buffer_add(&shared->head, bytes, kept);
        buffer_add(&shared->head, "\n", 1);
    } else if (shared->status >= 200) {
        bool moved = false;
        if (shared->status >= 300 && shared->status < 400 && shared->head.bytes != NULL) {
            for (const char *at = shared->head.bytes; *at != '\0';) {
                if (strncasecmp(at, "location:", 9) == 0) {
                    moved = true;
                }
                const char *next = strchr(at, '\n');
                if (next == NULL) {
                    break;
                }
                at = next + 1;
            }
        }
        if (!moved) {
            shared->head_done = true;
            pthread_cond_broadcast(&shared->changed);
        }
    }
    pthread_mutex_unlock(&shared->lock);
    return length;
}

static size_t http_stream_body(char *bytes, size_t size, size_t count, void *data) {
    HttpShared *shared = data;
    size_t length = size * count;
    pthread_mutex_lock(&shared->lock);
    shared->head_done = true;
    while (!shared->cancelled && shared->data.length > HTTP_STREAM_AHEAD) {
        pthread_cond_wait(&shared->changed, &shared->lock);
    }
    if (shared->cancelled) {
        pthread_mutex_unlock(&shared->lock);
        return 0;
    }
    buffer_add(&shared->data, bytes, length);
    pthread_cond_broadcast(&shared->changed);
    pthread_mutex_unlock(&shared->lock);
    return length;
}

// Called by curl about once a second, also while nothing comes: stops a
// transfer whose generator is gone.
static int http_stream_progress(void *data, long long a, long long b, long long c,
                                long long d) {
    (void)a, (void)b, (void)c, (void)d;
    HttpShared *shared = data;
    pthread_mutex_lock(&shared->lock);
    bool cancelled = shared->cancelled;
    pthread_mutex_unlock(&shared->lock);
    return cancelled ? 1 : 0;
}

static void *http_stream_thread(void *argument) {
    HttpShared *shared = argument;
    Curl *handle = curl.easy_init();
    int code = -1;
    char problem[256] = "";
    if (handle == NULL) {
        snprintf(problem, sizeof problem, "cannot start an HTTP request");
    } else {
        String *method = string_from_c(shared->method);
        String *url = string_from_c(shared->url);
        String *headers = string_from_c(shared->headers);
        String *body = destrier_string_new(shared->body, shared->body_length);
        CurlList *list = http_setup(&curl, handle, method, url, headers, body, problem);
        // The strings go at once (a leak check at the end of the program
        // must not find them while a stopped transfer winds down): curl
        // copied all but the body, which it reads from the plain copy.
        if (strcmp(shared->method, "GET") != 0 && strcmp(shared->method, "HEAD") != 0) {
            curl.easy_setopt(handle, CURL_POSTFIELDS, shared->body);
        }
        destrier_release(method);
        destrier_release(url);
        destrier_release(headers);
        destrier_release(body);
        curl.easy_setopt(handle, CURL_WRITEFUNCTION, http_stream_body);
        curl.easy_setopt(handle, CURL_WRITEDATA, shared);
        curl.easy_setopt(handle, CURL_HEADERFUNCTION, http_stream_header);
        curl.easy_setopt(handle, CURL_HEADERDATA, shared);
        curl.easy_setopt(handle, CURL_NOPROGRESS, 0L);
        curl.easy_setopt(handle, CURL_XFERINFOFUNCTION, http_stream_progress);
        curl.easy_setopt(handle, CURL_XFERINFODATA, shared);
        if (shared->milliseconds > 0) {
            // The timeout is the longest wait for the connection, and then
            // for each next piece of the body.
            long seconds = (long)((shared->milliseconds + 999) / 1000);
            curl.easy_setopt(handle, CURL_CONNECTTIMEOUT_MS, (long)shared->milliseconds);
            curl.easy_setopt(handle, CURL_LOW_SPEED_LIMIT, 1L);
            curl.easy_setopt(handle, CURL_LOW_SPEED_TIME, seconds);
#ifdef DESTRIER_HTTP_NATIVE
            curl.easy_setopt(handle, CURL_TIMEOUT_MS, (long)shared->milliseconds);
#endif
        }
        code = curl.easy_perform(handle);
        long status = 0;
        curl.easy_getinfo(handle, CURL_RESPONSE_CODE, &status);
        curl.slist_free_all(list);
        pthread_mutex_lock(&shared->lock);
        if (status > 0) {
            shared->status = status;
        }
        pthread_mutex_unlock(&shared->lock);
        if (code != 0) {
            http_rule_told(problem);
        }
        if (code != 0 && problem[0] == '\0') {
            snprintf(problem, sizeof problem, "%s", curl.easy_strerror(code));
        }
        curl.easy_cleanup(handle);
    }
    pthread_mutex_lock(&shared->lock);
    shared->code = code;
    memcpy(shared->problem, problem, sizeof problem);
    shared->finished = true;
    shared->head_done = true;
    pthread_cond_broadcast(&shared->changed);
    pthread_mutex_unlock(&shared->lock);
    http_shared_leave(shared);
    return NULL;
}

static void http_stream_drop(Object *object) {
    HttpShared *shared = ((HttpStream *)object)->shared;
    pthread_mutex_lock(&shared->lock);
    shared->cancelled = true;
    pthread_cond_broadcast(&shared->changed);
    pthread_mutex_unlock(&shared->lock);
    http_shared_leave(shared);
}

static void http_stream_iterator_drop(Object *object) {
    destrier_release(((HttpStreamIterator *)object)->stream);
}

static bool http_stream_next(Iterator *iterator, void *out) {
    HttpShared *shared = ((HttpStreamIterator *)iterator)->stream->shared;
    // What the program printed shows before it waits, which can be long.
    fflush(stdout);
    pthread_mutex_lock(&shared->lock);
    while (shared->data.length == 0 && !shared->finished) {
        pthread_cond_wait(&shared->changed, &shared->lock);
    }
    String *piece = NULL;
    if (shared->data.length > 0) {
        piece = http_piece('d', shared->data.bytes, shared->data.length);
        shared->data.length = 0;
        pthread_cond_broadcast(&shared->changed);
    } else if (shared->code != 0 && !shared->failure_told) {
        shared->failure_told = true;
        piece = http_piece('e', shared->problem, strlen(shared->problem));
    }
    pthread_mutex_unlock(&shared->lock);
    if (piece == NULL) {
        return false;
    }
    memcpy(out, &piece, sizeof piece);
    return true;
}

static Iterator *http_stream_start(Generator *generator) {
    HttpStream *stream = (HttpStream *)generator;
    HttpStreamIterator *iterator =
        destrier_allocate(sizeof(HttpStreamIterator), http_stream_iterator_drop);
    iterator->iterator.next = http_stream_next;
    destrier_retain(stream);
    iterator->stream = stream;
    // A generator is read once: a second loop over it gets nothing more
    // than what the first one left.
    stream->started = true;
    return &iterator->iterator;
}

// Starts a request whose body is read as it comes.
Generator *destrier_http_stream(String *method, String *url, String *headers, String *body,
                                int64_t timeout_word, const TypeInfo *info) {
    pthread_once(&curl_once, load_curl);
    HttpShared *shared = calloc(1, sizeof *shared);
    if (shared == NULL) {
        out_of_memory();
    }
    pthread_mutex_init(&shared->lock, NULL);
    pthread_cond_init(&shared->changed, NULL);
    shared->users = 1;
    shared->method = copy_text(method->bytes);
    shared->url = copy_text(url->bytes);
    shared->headers = copy_text(headers->bytes);
    shared->body = allocate_bytes((size_t)body->length + 1);
    memcpy(shared->body, body->bytes, (size_t)body->length);
    shared->body_length = body->length;
    shared->milliseconds = is_small(timeout_word) ? timeout_word >> 1 : 0;
    HttpStream *stream = destrier_allocate(sizeof(HttpStream), http_stream_drop);
    stream->generator.start = http_stream_start;
    stream->generator.element = info;
    stream->generator.pure = false;
    stream->shared = shared;
    pthread_t thread;
    if (curl.problem != NULL) {
        snprintf(shared->problem, sizeof shared->problem, "%s", curl.problem);
        shared->code = -1;
        shared->finished = shared->head_done = true;
    } else {
        shared->users = 2;
        if (pthread_create(&thread, NULL, http_stream_thread, shared) != 0) {
            shared->users = 1;
            snprintf(shared->problem, sizeof shared->problem, "cannot start a thread");
            shared->code = -1;
            shared->finished = shared->head_done = true;
        } else {
            pthread_detach(thread);
        }
    }
    return &stream->generator;
}

// Waits for the head of a streamed answer: as `destrier_http` gives it,
// with an empty body; or NULL, with why in `error`, when no answer came.
String *destrier_http_head(Generator *generator, String **error) {
    HttpShared *shared = ((HttpStream *)generator)->shared;
    fflush(stdout);
    pthread_mutex_lock(&shared->lock);
    while (!shared->head_done) {
        pthread_cond_wait(&shared->changed, &shared->lock);
    }
    String *answer = NULL;
    if (shared->finished && shared->code != 0 && shared->status == 0) {
        shared->failure_told = true;
        *error = string_from_c(shared->problem);
    } else {
        Buffer result = {0};
        char number[32];
        int written = snprintf(number, sizeof number, "%ld\n", shared->status);
        buffer_add(&result, number, (size_t)written);
        buffer_add(&result, shared->head.bytes == NULL ? "" : shared->head.bytes,
                   shared->head.length);
        buffer_add(&result, "\n", 1);
        answer = destrier_string_new(result.bytes, (int64_t)result.length);
        free(result.bytes);
    }
    pthread_mutex_unlock(&shared->lock);
    return answer;
}

// Writes the body of an answer into a file as it comes, and gives the rest
// as `destrier_http` does, with an empty body.
static size_t http_file_body(char *bytes, size_t size, size_t count, void *data) {
    return fwrite(bytes, size, count, data) * size;
}

String *destrier_http_download(String *method, String *url, String *headers, String *body,
                               int64_t timeout_word, String *path, String **error) {
    pthread_once(&curl_once, load_curl);
    if (curl.problem != NULL) {
        *error = string_from_c(curl.problem);
        return NULL;
    }
    FILE *file = fopen(path->bytes, "wb");
    if (file == NULL) {
        char message[600];
        snprintf(message, sizeof message, "cannot write %.256s: %s", path->bytes,
                 strerror(errno));
        *error = string_from_c(message);
        return NULL;
    }
    Curl *handle = curl.easy_init();
    if (handle == NULL) {
        fclose(file);
        *error = string_from_c("cannot start an HTTP request");
        return NULL;
    }
    char problem[256] = "";
    Buffer head = {0};
    CurlList *list = http_setup(&curl, handle, method, url, headers, body, problem);
    int64_t milliseconds = is_small(timeout_word) ? timeout_word >> 1 : 0;
    curl.easy_setopt(handle, CURL_WRITEFUNCTION, http_file_body);
    curl.easy_setopt(handle, CURL_WRITEDATA, file);
    curl.easy_setopt(handle, CURL_HEADERFUNCTION, http_header);
    curl.easy_setopt(handle, CURL_HEADERDATA, &head);
    if (milliseconds > 0) {
        long seconds = (long)((milliseconds + 999) / 1000);
        curl.easy_setopt(handle, CURL_CONNECTTIMEOUT_MS, (long)milliseconds);
        curl.easy_setopt(handle, CURL_LOW_SPEED_LIMIT, 1L);
        curl.easy_setopt(handle, CURL_LOW_SPEED_TIME, seconds);
#ifdef DESTRIER_HTTP_NATIVE
        curl.easy_setopt(handle, CURL_TIMEOUT_MS, (long)milliseconds);
#endif
    }
    int code = curl.easy_perform(handle);
    long status = 0;
    curl.easy_getinfo(handle, CURL_RESPONSE_CODE, &status);
    curl.slist_free_all(list);
    curl.easy_cleanup(handle);
    bool written = fclose(file) == 0;
    if (code != 0 || !written) {
        *error = string_from_c(code != 0 ? (problem[0] != '\0' ? problem : curl.easy_strerror(code))
                                         : strerror(errno));
        free(head.bytes);
        return NULL;
    }
    Buffer result = {0};
    char number[32];
    int length = snprintf(number, sizeof number, "%ld\n", status);
    buffer_add(&result, number, (size_t)length);
    buffer_add(&result, head.bytes == NULL ? "" : head.bytes, head.length);
    buffer_add(&result, "\n", 1);
    String *text = destrier_string_new(result.bytes, (int64_t)result.length);
    free(result.bytes);
    free(head.bytes);
    return text;
}

#else

// A page makes its requests with `fetch`: no streams there.
typedef struct HttpStream {
    Generator generator;
} HttpStream;

static bool http_stream_next(Iterator *iterator, void *out) {
    (void)iterator, (void)out;
    return false;
}

static Iterator *http_stream_start(Generator *generator) {
    (void)generator;
    Iterator *iterator = destrier_allocate(sizeof(Iterator), NULL);
    iterator->next = http_stream_next;
    return iterator;
}

Generator *destrier_http_stream(String *method, String *url, String *headers, String *body,
                                int64_t timeout_word, const TypeInfo *info) {
    (void)method, (void)url, (void)headers, (void)body, (void)timeout_word;
    HttpStream *stream = destrier_allocate(sizeof(HttpStream), NULL);
    stream->generator.start = http_stream_start;
    stream->generator.element = info;
    stream->generator.pure = false;
    return &stream->generator;
}

String *destrier_http_head(Generator *generator, String **error) {
    (void)generator;
    *error = string_from_c("a page cannot stream HTTP answers");
    return NULL;
}

String *destrier_http_download(String *method, String *url, String *headers, String *body,
                               int64_t timeout_word, String *path, String **error) {
    (void)method, (void)url, (void)headers, (void)body, (void)timeout_word, (void)path;
    *error = string_from_c("a page cannot download into files");
    return NULL;
}

#endif

// The lines of tagged pieces (see above), each tagged the same way: a
// line ends at "\n" (a "\r" before it goes too); the last one may end
// without. A piece telling a failure comes after the lines before it.
typedef struct PieceLines {
    Generator generator;
    Generator *source;
} PieceLines;

typedef struct PieceLinesIterator {
    Iterator iterator;
    Iterator *source;
    Buffer partial;
    size_t taken;     // bytes of `partial` already given as lines
    size_t searched;  // bytes after those known to hold no line break
    String *failure;
    bool ended;
} PieceLinesIterator;

static void piece_lines_drop(Object *object) {
    destrier_release(((PieceLines *)object)->source);
}

static void piece_lines_iterator_drop(Object *object) {
    PieceLinesIterator *lines = (PieceLinesIterator *)object;
    destrier_release(lines->source);
    destrier_release(lines->failure);
    free(lines->partial.bytes);
}

static bool piece_lines_next(Iterator *iterator, void *out) {
    PieceLinesIterator *lines = (PieceLinesIterator *)iterator;
    for (;;) {
        char *bytes = lines->partial.bytes == NULL ? NULL : lines->partial.bytes + lines->taken;
        size_t length = lines->partial.length - lines->taken;
        char *end = length == lines->searched
                        ? NULL
                        : memchr(bytes + lines->searched, '\n', length - lines->searched);
        lines->searched = end != NULL ? 0 : length;
        if (end != NULL || (lines->ended && length > 0)) {
            size_t taken = end != NULL ? (size_t)(end - bytes) + 1 : length;
            size_t kept = end != NULL ? (size_t)(end - bytes) : taken;
            if (kept > 0 && bytes[kept - 1] == '\r') {
                kept--;
            }
            String *line = http_piece('d', bytes, kept);
            lines->taken += taken;
            lines->searched = 0;
            memcpy(out, &line, sizeof line);
            return true;
        }
        if (lines->ended) {
            if (lines->failure != NULL) {
                String *failure = lines->failure;
                lines->failure = NULL;
                memcpy(out, &failure, sizeof failure);
                return true;
            }
            return false;
        }
        if (lines->taken > 0) {
            memmove(lines->partial.bytes, bytes, length);
            lines->partial.length = length;
            lines->taken = 0;
        }
        String *piece = NULL;
        if (!destrier_iterator_next(lines->source, &piece)) {
            lines->ended = true;
            continue;
        }
        if (piece->length > 0 && piece->bytes[0] == 'd') {
            buffer_add(&lines->partial, piece->bytes + 1, (size_t)piece->length - 1);
            destrier_release(piece);
        } else {
            destrier_release(lines->failure);
            lines->failure = piece;
            lines->ended = true;
        }
    }
}

static Iterator *piece_lines_start(Generator *generator) {
    PieceLines *lines = (PieceLines *)generator;
    PieceLinesIterator *iterator =
        destrier_allocate(sizeof(PieceLinesIterator), piece_lines_iterator_drop);
    memset((char *)iterator + sizeof(Object), 0, sizeof *iterator - sizeof(Object));
    iterator->iterator.next = piece_lines_next;
    iterator->source = destrier_generator_start(lines->source);
    return &iterator->iterator;
}

Generator *destrier_piece_lines(Generator *source, const TypeInfo *info) {
    PieceLines *lines = destrier_allocate(sizeof(PieceLines), piece_lines_drop);
    lines->generator.start = piece_lines_start;
    lines->generator.element = info;
    lines->generator.pure = false;
    destrier_retain(source);
    lines->source = source;
    return &lines->generator;
}

// ----- The thread pool -------------------------------------------------------
//
// The compiler turns a block whose statements can overlap into a *block*:
// one function per statement (a *node*) and the edges of the dependency
// graph between them, as a constant `BlockInfo`. `destrier_run_block` runs it
// and returns once every node has finished, so the statements' bindings,
// which live in the caller's stack frame, outlive every task that reads them.
//
// A node is queued only once every node it waits for has finished, so a
// worker never waits in the middle of a node. A thread that waits for a
// block to finish runs other queued nodes meanwhile. Each thread has its own
// queue: it takes its newest node first, and an idle thread steals the
// oldest node of another queue. A thread with nothing to do spins for a
// moment, then sleeps until a node is queued (one sleeper is woken per node)
// or the block it waits for finishes (its owner is woken).
//
// A node returns 0 when it finishes, or 1 when it leaves the function early
// (`?`, `return`, `fail`), having stored what the function returns in the
// frame. The earliest exit in source order wins: nodes written after it that
// have not started are skipped, nodes before it still run (spec item 43). A
// panic counts as an exit, and is raised again once the block is done.
//
// When the pool is busy (more queued nodes than threads), or a block's past
// runs held too little work to gain from the pool, the block runs its nodes
// one after the other on the calling thread instead, in source order, which
// respects every edge. This keeps deep recursion from flooding the queues
// with tiny tasks, and costs little more than plain calls.

typedef struct Block Block;
typedef int32_t (*NodeFunction)(void *frame, Block *block, int32_t node);

typedef struct Successor {
    int32_t node;  // the node that waits
    int32_t edge;  // the edge's index in the block
} Successor;

typedef struct NodeInfo {
    NodeFunction run;
    int32_t predecessors;  // how many edges the node waits for
    int32_t successor_count;
    const Successor *successors;
} NodeInfo;

// How much a block could gain from the pool, from its past runs: blocks
// with too little to gain run in order (see `should_run_in_parallel`). Written only
// when a run is measured, so that threads running the same block (a
// recursion) do not fight over its cache line.
struct BlockProfile {
    _Atomic int64_t runs;     // measured runs
    _Atomic int64_t average;  // nanoseconds `parallel_gain` gives, a moving average
    // For split statements (`destrier_split_wanted`): one more than the
    // shallowest stack depth (see `stack_depth`) at which a run gained too
    // little, or 0 while no run did.
    // For `map`, `filter` and `fold`: CROWDED when the calls were found to
    // slow each other down on several threads (see `run_chunks`).
    _Atomic int64_t depth_limit;
    // The order `run_in_order` runs the block's nodes in, worked out on its
    // first run in order (see `in_order_plan`), or NULL.
    _Atomic(int32_t *) order;
    // For blocks: how long a run takes from start to end on the pool and in
    // order, nanoseconds as moving averages, or 0 before the first (see
    // `slower_on_pool`).
    _Atomic int64_t pool_time;
    _Atomic int64_t order_time;
};

typedef struct BlockInfo {
    int32_t node_count;
    int32_t edge_count;
    const NodeInfo *nodes;
    BlockProfile *profile;
    // Nodes from this index on are helpers the compiler adds (comparing
    // paths, freeing a value after its last use), not statements. Run in
    // order, a helper runs as soon as what it waits for is done.
    int32_t statement_count;
} BlockInfo;

enum { NODE_DONE = 0, NODE_EXITED = 1, NODE_PANICKED = 2, NODE_SKIPPED = 3 };

struct Block {
    const BlockInfo *info;
    void *frame;
    bool parallel;
    int64_t depth;               // `stack_depth` where the block was run
    Limit *limit;                // the limit its nodes run under, or NULL
#ifdef DESTRIER_OBSERVE
    TraceContext *trace;  // the span they are in, or NULL
#endif
    int32_t owner;               // the thread waiting for the block
    _Atomic int32_t remaining;   // nodes not finished yet (see `finish_node`)
    _Atomic int32_t exit_index;  // the earliest node that left, or INT32_MAX
    _Atomic int64_t work;        // nanoseconds of work in the nodes
    int64_t *node_work;          // per node
    _Atomic int32_t *waiting;    // per node: edges not released yet
    _Atomic bool *released;      // per edge
    int8_t *status;              // per node, read once the block is done
    char **panic_messages;       // per node
};

typedef struct Task {
    Block *block;
    int32_t node;
} Task;

#define CACHE_LINE 64

// A thread's queue: a ring buffer behind a lock. `count` may be read
// without the lock, to skip empty queues when stealing.
typedef struct Queue {
    _Alignas(CACHE_LINE) pthread_mutex_t lock;
    Task *tasks;
    size_t head;
    _Atomic size_t count;
    size_t capacity;
} Queue;

// Where a thread sleeps. `sleeping` is set by the thread before it checks
// for work one last time, and cleared by whoever wakes it.
typedef struct Parker {
    _Alignas(CACHE_LINE) _Atomic int32_t sleeping;
    bool notified;
    pthread_mutex_t lock;
    pthread_cond_t condition;
} Parker;

static int thread_count = 1;
// The pool's queues and parkers: one per worker, the first for the script's
// thread, and one more for Apple's main thread (`pool_main_slot`),
// which runs the graphics module's window and its splits (issue #277). A
// thread with a slot of its own is woken alone: two threads that shared one
// parker took each other's wake-ups and slept for good.
static _Atomic int slot_count = 1;
// Past those, slots for threads that run the work of `within` and
// `first_of` (`destrier_first_finished`), looked at only once one is used.
#define MOST_GUESTS 32
static int first_guest = 1;
static Queue *queues;
static Parker *parkers;
static _Alignas(CACHE_LINE) _Atomic int64_t queued;
static _Alignas(CACHE_LINE) _Atomic int32_t sleepers;
static _Alignas(CACHE_LINE) _Atomic bool pool_ready;
static pthread_once_t pool_once = PTHREAD_ONCE_INIT;
// Counts blocks so that one run in 16 is measured: a per-thread count, so
// that it costs no shared write.
static _Thread_local uint32_t tick;
// What a block's work is measured with. A thread waiting for a block runs
// nodes of any block meanwhile, or sleeps: that time is not the waiting
// node's work, but the work of the block it waits for is. So a thread adds
// up the time it spends waiting for blocks (`waited`) and the work of those
// blocks (`awaited_work`), and a node's work is its time minus the first
// plus the second.
static _Thread_local int64_t waited;
static _Thread_local int64_t awaited_work;

// Statistics printed at the end when DESTRIER_STATS is set, used by tests to
// check that work really overlapped. Counted only then: they are shared
// counters, which would cost every node a contended write.
static bool statistics;
static _Atomic int64_t parallel_blocks;
static _Atomic int64_t sequential_blocks;
static _Atomic int64_t nodes_run;
// Threads running a node (not counting time asleep waiting for a block).
static _Atomic int32_t busy_threads;
static _Atomic int32_t peak_busy;
static _Thread_local int32_t node_depth;
static _Atomic int64_t edges_dropped;
// Pairs of items whose keys `destrier_list_map_keyed` compared.
static _Atomic int64_t item_pairs;

static void print_statistics(void) {
    if (getenv("DESTRIER_STATS") == NULL) {
        return;
    }
    fprintf(stderr,
            "stats: threads %d, parallel blocks %" PRId64 ", sequential blocks %" PRId64
            ", nodes %" PRId64 ", peak busy threads %d, edges dropped early %" PRId64
            ", peak objects %" PRId64 ", item pairs compared %" PRId64 "\n",
            thread_count, atomic_load(&parallel_blocks), atomic_load(&sequential_blocks),
            atomic_load(&nodes_run), (int)atomic_load(&peak_busy), atomic_load(&edges_dropped),
            atomic_load(&peak_objects), atomic_load(&item_pairs));
}

static void become_busy(void) {
    int32_t busy = atomic_fetch_add(&busy_threads, 1) + 1;
    int32_t peak = atomic_load(&peak_busy);
    while (busy > peak && !atomic_compare_exchange_weak(&peak_busy, &peak, busy)) {
    }
}

static inline void cpu_relax(void) {
#if defined(__x86_64__) || defined(__i386__)
    __builtin_ia32_pause();
#elif defined(__aarch64__)
    __asm__ __volatile__("yield");
#endif
}

static void notify(Parker *parker) {
    pthread_mutex_lock(&parker->lock);
    parker->notified = true;
    pthread_cond_signal(&parker->condition);
    pthread_mutex_unlock(&parker->lock);
}

// Wakes the given thread if it sleeps.
static void wake_thread(int index) {
    Parker *parker = &parkers[index];
    int32_t expected = 1;
    if (atomic_load(&parker->sleeping) == 1 &&
        atomic_compare_exchange_strong(&parker->sleeping, &expected, 0)) {
        notify(parker);
    }
}

// Wakes one sleeping thread, if any: a node was queued.
static void wake_one(void) {
    if (atomic_load(&sleepers) == 0) {
        return;
    }
    for (int offset = 1; offset <= slot_count; offset++) {
        Parker *parker = &parkers[(thread_index + offset) % slot_count];
        int32_t expected = 1;
        if (atomic_load(&parker->sleeping) == 1 &&
            atomic_compare_exchange_strong(&parker->sleeping, &expected, 0)) {
            notify(parker);
            return;
        }
    }
}

// Sleeps until woken, unless there is work or the awaited block is done.
// The sleeper sets its flag and counts itself before checking, and a waker
// changes what is checked before reading the count and the flag, so no
// wake-up is lost (all of these are sequentially consistent).
static void park(_Atomic int32_t *remaining) {
    Parker *parker = &parkers[thread_index];
    atomic_store(&parker->sleeping, 1);
    atomic_fetch_add(&sleepers, 1);
    if (atomic_load(&queued) > 0 || atomic_load(remaining) <= 0) {
        int32_t expected = 1;
        if (atomic_compare_exchange_strong(&parker->sleeping, &expected, 0)) {
            atomic_fetch_sub(&sleepers, 1);
            return;
        }
        // Someone is waking this thread already: take the notification.
    }
    if (statistics && node_depth > 0) {
        atomic_fetch_sub(&busy_threads, 1);
    }
    pthread_mutex_lock(&parker->lock);
    while (!parker->notified) {
        pthread_cond_wait(&parker->condition, &parker->lock);
    }
    parker->notified = false;
    pthread_mutex_unlock(&parker->lock);
    atomic_fetch_sub(&sleepers, 1);
    if (statistics && node_depth > 0) {
        become_busy();
    }
}

// Queues a node on this thread's queue. With `eager` false, no sleeping
// thread is woken for the first node of the queue: this thread takes that
// one itself right after (it calls this only when it goes back to its queue
// next), and a chain of nodes stays on one thread without a system call.
static void push_task(Block *block, int32_t node, bool eager) {
    sharing_resume();
    Queue *queue = &queues[thread_index];
    pthread_mutex_lock(&queue->lock);
    size_t count = atomic_load_explicit(&queue->count, memory_order_relaxed);
    if (count == queue->capacity) {
        size_t capacity = queue->capacity == 0 ? 64 : queue->capacity * 2;
        Task *tasks = allocate_bytes(capacity * sizeof(Task));
        for (size_t index = 0; index < count; index++) {
            tasks[index] = queue->tasks[(queue->head + index) % queue->capacity];
        }
        free(queue->tasks);
        queue->tasks = tasks;
        queue->head = 0;
        queue->capacity = capacity;
    }
    queue->tasks[(queue->head + count) % queue->capacity] = (Task){block, node};
    atomic_store_explicit(&queue->count, count + 1, memory_order_relaxed);
    pthread_mutex_unlock(&queue->lock);
    atomic_fetch_add(&queued, 1);
    if (eager || count > 0) {
        wake_one();
    }
}

// The newest task of this thread's queue, or else the oldest of another's.
// Tasks of blocks shallower than `least` (see `stack_depth`) are left
// alone; INT64_MIN takes any. `idle`: the thread is not counted in
// `running_threads`, and is once it has a task.
static bool find_task(Task *out, int64_t least, bool idle) {
    for (int offset = 0; offset < slot_count; offset++) {
        int index = (thread_index + offset) % slot_count;
        Queue *queue = &queues[index];
        if (atomic_load_explicit(&queue->count, memory_order_relaxed) == 0) {
            continue;
        }
        pthread_mutex_lock(&queue->lock);
        size_t count = atomic_load_explicit(&queue->count, memory_order_relaxed);
        bool found = count > 0;
        if (found) {
            size_t position = offset == 0 ? (queue->head + count - 1) % queue->capacity : queue->head;
            if (queue->tasks[position].block->depth < least) {
                found = false;
            } else {
                *out = queue->tasks[position];
                if (offset != 0) {
                    queue->head = (queue->head + 1) % queue->capacity;
                }
                atomic_store_explicit(&queue->count, count - 1, memory_order_relaxed);
            }
        }
        pthread_mutex_unlock(&queue->lock);
        if (found) {
            if (idle) {
                atomic_fetch_add(&running_threads, 1);
            }
            atomic_fetch_sub(&queued, 1);
            return true;
        }
    }
    return false;
}

// Returns false when the edge was already released. `eager` as for
// `push_task`.
static bool release_edge(Block *block, Successor successor, bool eager) {
    if (atomic_exchange(&block->released[successor.edge], true)) {
        return false;
    }
    if (atomic_fetch_sub(&block->waiting[successor.node], 1) == 1) {
        push_task(block, successor.node, eager);
    }
    return true;
}

static int64_t now(void) {
    struct timespec time;
    clock_gettime(CLOCK_MONOTONIC, &time);
    return (int64_t)time.tv_sec * 1000000000 + time.tv_nsec;
}

// Runs a node of a block on the pool.
// How deep a thread is in the work it does, in bytes of stack, counting
// the depth of the block that handed it its current node: a node of a
// recursion stolen by another thread is as deep there as where it was
// split. In a recursion, the deeper a call, the less work it does, which
// is what split statements need to know (see `destrier_split_wanted`).
static _Thread_local char *stack_base;

static inline int64_t stack_depth(void) {
    char *here = __builtin_frame_address(0);
    if (stack_base == NULL) {
        stack_base = here;
    }
    return stack_base - here;
}

// The stack address at which this thread last found a split statement too
// deep to split: functions with split statements called below it (with a
// lower frame address) skip asking, and run as written. A node run by the
// pool starts with none.
_Thread_local char *destrier_split_floor;
#ifdef DESTRIER_WINDOWS
// Generated code reaches the floor through this on Windows: MinGW's GCC
// emulates thread-local variables, which LLVM's code cannot read directly.
char **destrier_split_floor_place(void) {
    return &destrier_split_floor;
}
#endif

// Counts a node as finished. The last one of a block whose owner is another
// thread lets that thread go on: it is counted as running first, which
// `remaining` tells it by going to BLOCK_HANDED instead of zero.
#define BLOCK_HANDED (-1)

static void finish_node(Block *block) {
    // Read before the count: once no node is left, the owner may return and
    // the block, which lives in the owner's stack frame, is gone.
    int owner = block->owner;
    int32_t left = atomic_load(&block->remaining);
    for (;;) {
        if (left == 1) {
            // Only this node is left, so nobody else changes the count.
            if (owner == thread_index) {
                atomic_store(&block->remaining, 0);
                return;
            }
            sharing_resume();
            atomic_fetch_add(&running_threads, 1);
            atomic_store(&block->remaining, BLOCK_HANDED);
            wake_thread(owner);
            return;
        }
        if (atomic_compare_exchange_weak(&block->remaining, &left, left - 1)) {
            return;
        }
    }
}

// The function leaves through this node, unless one written earlier does.
static void leave_node(Block *block, int32_t node) {
    int32_t earliest = atomic_load(&block->exit_index);
    while (node < earliest &&
           !atomic_compare_exchange_weak(&block->exit_index, &earliest, node)) {
    }
}

static void run_node(Block *block, int32_t node) {
    int8_t status;
    if (atomic_load(&block->exit_index) < node) {
        // Written after an exit that already happened: cancelled.
        status = NODE_SKIPPED;
    } else if (block->limit != NULL && limit_over(block->limit)) {
        // Nobody waits for it any more.
        status = NODE_PANICKED;
        block->panic_messages[node] = copy_text(LIMIT_MARK);
        leave_node(block, node);
    } else {
        Limit *outer_limit = current_limit;
        current_limit = block->limit;
#ifdef DESTRIER_OBSERVE
        TraceContext *outer_trace = trace_current;
        trace_current = block->trace;
#endif
        if (node_depth++ == 0 && statistics) {
            become_busy();
        }
        if (statistics) {
            atomic_fetch_add(&nodes_run, 1);
        }
        int64_t started = now();
        int64_t outer_waited = waited;
        int64_t outer_awaited = awaited_work;
        waited = 0;
        awaited_work = 0;
        Boundary here;
        here.outer = boundary;
        here.stays = stays_here;
        char *outer_base = stack_base;
        char *outer_floor = destrier_split_floor;
        destrier_split_floor = NULL;
        stack_base = (char *)__builtin_frame_address(0) + block->depth;
        if (sigsetjmp(here.jump, 0) == 0) {
            boundary = &here;
            int32_t result = block->info->nodes[node].run(block->frame, block, node);
            status = result == 0 ? NODE_DONE : NODE_EXITED;
        } else {
            status = NODE_PANICKED;
            block->panic_messages[node] = panic_message;
            panic_message = NULL;
        }
        boundary = here.outer;
        stack_base = outer_base;
        destrier_split_floor = outer_floor;
        int64_t work = now() - started - waited + awaited_work;
        waited = outer_waited;
        awaited_work = outer_awaited;
        block->node_work[node] = work;
        atomic_fetch_add_explicit(&block->work, work, memory_order_relaxed);
        if (--node_depth == 0 && statistics) {
            atomic_fetch_sub(&busy_threads, 1);
        }
        current_limit = outer_limit;
#ifdef DESTRIER_OBSERVE
        trace_current = outer_trace;
#endif
        if (status != NODE_DONE) {
            leave_node(block, node);
        }
    }
    block->status[node] = status;
    const NodeInfo *info = &block->info->nodes[node];
    for (int32_t index = 0; index < info->successor_count; index++) {
        release_edge(block, info->successors[index], false);
    }
    finish_node(block);
}

// About how many times a thread with nothing to do checks again before it
// sleeps: waking a sleeping thread costs a system call on both sides, far
// more than most nodes.
#define SPINS 4000

// How many threads have nothing to do (they spin or sleep in
// `help_until_done`). Read by the code of split statements before anything
// else, so that when every thread is busy a split statement costs one load:
// see `destrier_split_wanted`. Starts at 1 so that the first split statement
// starts the pool, which sets the real count.
_Alignas(CACHE_LINE) _Atomic int32_t destrier_idle_threads = 1;

// Runs queued nodes until `remaining` reaches zero. `idle`: the thread is
// counted in `destrier_idle_threads` already (a new worker). `least`: only
// nodes of blocks at least this deep run meanwhile (see `run_on_pool`).
static void help_until_done(_Atomic int32_t *remaining, bool idle, int64_t least) {
    for (;;) {
        if (atomic_load(remaining) <= 0) {
            break;
        }
        Task task;
        if (find_task(&task, least, idle)) {
            if (idle) {
                atomic_fetch_sub_explicit(&destrier_idle_threads, 1, memory_order_relaxed);
                idle = false;
            }
            run_node(task.block, task.node);
            continue;
        }
        if (!idle) {
            atomic_fetch_add_explicit(&destrier_idle_threads, 1, memory_order_relaxed);
            atomic_fetch_sub(&running_threads, 1);
            idle = true;
        }
        for (int spin = 0; spin < SPINS; spin++) {
            cpu_relax();
            if ((least == INT64_MIN && atomic_load_explicit(&queued, memory_order_relaxed) > 0) ||
                atomic_load_explicit(remaining, memory_order_relaxed) <= 0) {
                break;
            }
        }
        if (atomic_load(remaining) <= 0) {
            break;
        }
        if (find_task(&task, least, idle)) {
            atomic_fetch_sub_explicit(&destrier_idle_threads, 1, memory_order_relaxed);
            idle = false;
            run_node(task.block, task.node);
            continue;
        }
        if (least != INT64_MIN && atomic_load(&queued) > 0) {
            // Queued nodes this thread leaves alone: no sleeping, since
            // nothing would wake it.
            continue;
        }
        park(remaining);
    }
    // An idle thread goes on only once another finished its block, and
    // counted it as running; one still running then is counted twice.
    if (idle) {
        atomic_fetch_sub_explicit(&destrier_idle_threads, 1, memory_order_relaxed);
    } else if (atomic_load(remaining) == BLOCK_HANDED) {
        atomic_fetch_sub(&running_threads, 1);
    }
}

// Asked now and then by a thread running Destrier code: whether it is the
// only one, to count without atomic steps (see `running_threads`).
static inline void sharing_check(void) {
    if (atomic_load_explicit(&destrier_sharing, memory_order_relaxed) != 0 && !serial_thread &&
        !atomic_load_explicit(&sharing_always, memory_order_relaxed) &&
        atomic_load(&queued) == 0 && atomic_load(&running_threads) == 1) {
        atomic_store(&destrier_sharing, 0);
    }
}

static void prepare_thread_stack(void);

static void *worker_main(void *argument) {
    thread_index = (int)(intptr_t)argument;
    prepare_thread_stack();
    _Atomic int32_t never = 1;
    help_until_done(&never, true, INT64_MIN);
    return NULL;
}

#if defined(__linux__) && !defined(__ANDROID__)
#include <sched.h>
// The processors a cgroup's CPU limit (cgroup v2 `cpu.max`, v1
// `cpu.cfs_quota_us` / `cpu.cfs_period_us`) lets the program use, rounded
// up, or 0 when there is no limit.
static long cgroup_processors(void) {
    long long quota = -1, period = 0;
    FILE *file = fopen("/sys/fs/cgroup/cpu.max", "r");
    if (file != NULL) {
        char first[32] = {0};
        if (fscanf(file, "%31s %lld", first, &period) == 2 && strcmp(first, "max") != 0) {
            quota = strtoll(first, NULL, 10);
        }
        fclose(file);
    } else {
        file = fopen("/sys/fs/cgroup/cpu/cpu.cfs_quota_us", "r");
        if (file != NULL) {
            if (fscanf(file, "%lld", &quota) != 1) {
                quota = -1;
            }
            fclose(file);
        }
        file = fopen("/sys/fs/cgroup/cpu/cpu.cfs_period_us", "r");
        if (file != NULL) {
            if (fscanf(file, "%lld", &period) != 1) {
                period = 0;
            }
            fclose(file);
        }
    }
    if (quota <= 0 || period <= 0) {
        return 0;
    }
    return (long)((quota + period - 1) / period);
}
#endif

// How many threads the pool gets when DESTRIER_THREADS does not say: the
// processors this program may run on. A container sees every processor of
// its host in `sysconf`; the ones it may use (its affinity) and its CPU
// limit can be far fewer, and each thread keeps memory of its own (its
// allocator's pages), so threads past those cost memory for nothing.
static long usable_processors(void) {
    long count = sysconf(_SC_NPROCESSORS_ONLN);
#if defined(__linux__) && !defined(__ANDROID__)
    cpu_set_t set;
    if (sched_getaffinity(0, sizeof set, &set) == 0) {
        long allowed = CPU_COUNT(&set);
        if (allowed > 0 && (count <= 0 || allowed < count)) {
            count = allowed;
        }
    }
    long limit = cgroup_processors();
    if (limit > 0 && (count <= 0 || limit < count)) {
        count = limit;
    }
#endif
    return count;
}

static void start_pool(void) {
    statistics = getenv("DESTRIER_STATS") != NULL;
    long count = 0;
    const char *wanted = getenv("DESTRIER_THREADS");
    if (wanted != NULL) {
        count = strtol(wanted, NULL, 10);
    }
    if (count <= 0) {
        count = usable_processors();
    }
    if (count <= 0) {
        count = 1;
    }
    // One slot is kept for the main thread.
    if (count > MAXIMUM_THREADS - 1 - MOST_GUESTS) {
        count = MAXIMUM_THREADS - 1 - MOST_GUESTS;
    }
    long slots = count + 1 + MOST_GUESTS;
    queues = aligned_alloc(CACHE_LINE, (size_t)slots * sizeof(Queue));
    parkers = aligned_alloc(CACHE_LINE, (size_t)slots * sizeof(Parker));
    if (queues == NULL || parkers == NULL) {
        out_of_memory();
    }
    memset(queues, 0, (size_t)slots * sizeof(Queue));
    memset(parkers, 0, (size_t)slots * sizeof(Parker));
    for (long index = 0; index < slots; index++) {
        pthread_mutex_init(&queues[index].lock, NULL);
        pthread_mutex_init(&parkers[index].lock, NULL);
        pthread_cond_init(&parkers[index].condition, NULL);
    }
    thread_count = (int)count;
    slot_count = (int)count + 1;
    first_guest = (int)count + 1;
    // Every worker starts idle (and counted).
    atomic_store(&destrier_idle_threads, (int32_t)count - 1);
    pthread_attr_t attributes;
    pthread_attr_init(&attributes);
    pthread_attr_setdetachstate(&attributes, PTHREAD_CREATE_DETACHED);
    // Deep recursion runs on workers too.
    pthread_attr_setstacksize(&attributes, (size_t)256 * 1024 * 1024);
    for (long index = 1; index < count; index++) {
        pthread_t thread;
        if (pthread_create(&thread, &attributes, worker_main, (void *)(intptr_t)index) != 0) {
            // Fewer threads than asked for: the pool works with what it has.
            thread_count = (int)index;
            atomic_fetch_sub(&destrier_idle_threads, (int32_t)(count - index));
            break;
        }
    }
    pthread_attr_destroy(&attributes);
    atomic_store_explicit(&pool_ready, true, memory_order_release);
}

static inline void ensure_pool(void) {
    if (!atomic_load_explicit(&pool_ready, memory_order_acquire)) {
        pthread_once(&pool_once, start_pool);
    }
}

#if defined(__APPLE__) && !defined(DESTRIER_WEB)
// Gives the calling thread (Apple's main thread, which runs the jobs the
// script hands it) the pool's last slot, apart from the script's thread,
// whose slot it shared before.
static void pool_main_slot(void) {
    ensure_pool();
    thread_index = first_guest - 1;
}
#endif

// Below this many nanoseconds of work that could overlap, handing nodes to
// other threads costs more than it gains.
#define WORTH_SPLITTING 20000

// The profile of the block `destrier_split_wanted` said yes to, which runs
// right after: its own average does not count then.
static _Thread_local BlockProfile *split_approved;
// Set with it, for `run_on_pool`.
static _Thread_local bool running_split;

// A block runs on the pool when the pool has room and the block's past runs
// held enough work that could overlap. Its first runs always use the pool, and now and then
// (one block in 1024 per thread) one that came close to the line is tried
// again while threads are idle, so a block whose work grew (or whose first
// calls were the short ones of a recursion) gets another chance. A block far
// below the line is not: waking a thread for it costs more than its whole
// run (in a JSON parse, 400 such tries of blocks gaining 1 us each cost 30
// ms on 4 threads), and its timed runs in order (`run_in_order`, one in 256)
// already move its average when its work grows.
#define WORTH_TRYING_AGAIN (WORTH_SPLITTING / 4)

// The work of a node on the pool is measured with what the pool adds to it:
// locks, waking threads, waiting for a processor. For a small block that is
// more than the block's own work, and it looked worth the pool because it
// ran there (an app's layout took five times as long on 4 threads as on
// one). So a block that gains less than this runs in order one time in 16,
// and what it could gain is learned from those runs.
#define WORTH_CHECKING (100 * WORTH_SPLITTING)
static _Thread_local bool check_in_order;

// The work of a block says what it could gain, not what it does gain: once
// several threads run, references are counted with atomic operations and the
// objects its nodes share move from one processor's cache to the other's.
// The frames of an app with widgets took a quarter longer on four threads
// than on one for that. So the blocks that are checked are also timed from
// start to end both ways, and one that takes longer on the pool runs in
// order, but for one run in 64, which tries again.
static bool slower_on_pool(const BlockProfile *profile) {
    int64_t order = atomic_load_explicit(&profile->order_time, memory_order_relaxed);
    return order != 0 && atomic_load_explicit(&profile->pool_time, memory_order_relaxed) > order;
}

static void record_time(_Atomic int64_t *kept, int64_t time) {
    int64_t average = atomic_load_explicit(kept, memory_order_relaxed);
    int64_t next = average == 0 ? time : average + (time - average) / 8;
    int64_t step = next > average ? next - average : average - next;
    // Small moves are not written: see `record_average`.
    if (step * 32 > average) {
        atomic_store_explicit(kept, next, memory_order_relaxed);
    }
}

static bool should_run_in_parallel(const BlockInfo *info) {
    if (thread_count <= 1 || serial_thread || stays_here > 0 ||
        atomic_load_explicit(&queued, memory_order_relaxed) >= thread_count ||
        in_atomic_group()) {
        return false;
    }
    if (split_approved != NULL && split_approved == info->profile) {
        // `destrier_split_wanted` just said yes for this block.
        split_approved = NULL;
        running_split = true;
        return true;
    }
    if (atomic_load_explicit(&info->profile->runs, memory_order_relaxed) < 4) {
        return true;
    }
    int64_t average = atomic_load_explicit(&info->profile->average, memory_order_relaxed);
    if (average >= WORTH_SPLITTING) {
        if (average < WORTH_CHECKING) {
            if ((tick & 15) == 0 ||
                atomic_load_explicit(&info->profile->order_time, memory_order_relaxed) == 0) {
                check_in_order = true;
                return false;
            }
            return !slower_on_pool(info->profile) || (tick & 63) == 1;
        }
        return true;
    }
    return (tick & 1023) == 0 && average >= WORTH_TRYING_AGAIN &&
           atomic_load_explicit(&sleepers, memory_order_relaxed) > 0;
}

static int64_t stack_depth(void);

// Whether the parts of a split statement should run as a block now, rather
// than the statement as written (the compiler turns `f(a) + f(b)` into both
// and asks this first; see src/codegen/split.rs). Only when some thread is
// idle with no queued node waiting for it, and the block's past runs say
// that, this deep, its parts are worth the pool: in a recursion, the calls
// near the top split while threads are free, and the rest run as plain
// calls, which LLVM optimizes as usual. One block in 1024 tries anyway, in
// case calls this deep got bigger.
int32_t destrier_split_wanted(BlockProfile *profile) {
    if (serial_thread) {
        // Never, on this thread: no call on it asks again.
        destrier_split_floor = (char *)UINTPTR_MAX;
        return 0;
    }
    ensure_pool();
    if (thread_count <= 1 || stays_here > 0 || in_atomic_group()) {
        return 0;
    }
    if (atomic_load_explicit(&destrier_idle_threads, memory_order_relaxed) <=
        atomic_load_explicit(&queued, memory_order_relaxed)) {
        return 0;
    }
    int64_t limit = atomic_load_explicit(&profile->depth_limit, memory_order_relaxed);
    if (limit == 0 || stack_depth() < limit - 1 || (++tick & 1023) == 0) {
        split_approved = profile;
        destrier_split_floor = NULL;
        return 1;
    }
    // The calls this one makes are deeper still: they go straight to their
    // plain copy (see `destrier_split_floor`).
    destrier_split_floor = __builtin_frame_address(0);
    return 0;
}

// Learns how deep a split statement's block stops being worth the pool: a
// run that gained too little makes that depth the limit, a run that gained
// enough at or below the limit moves it past.
static void record_depth(BlockProfile *profile, int64_t depth, int64_t gain) {
    int64_t limit = atomic_load_explicit(&profile->depth_limit, memory_order_relaxed);
    if (gain < WORTH_SPLITTING) {
        if (limit == 0 || depth < limit - 1) {
            atomic_store_explicit(&profile->depth_limit, depth + 1, memory_order_relaxed);
        }
    } else if (limit != 0 && depth >= limit - 1) {
        atomic_store_explicit(&profile->depth_limit, depth + 2, memory_order_relaxed);
    }
}

// Every thread running a block (or a `map` over a pure function) reads its
// profile, so a write to it costs each of them a cache miss: a recursion
// whose calls all run one block made this line bounce between cores on
// every call. So a profile is written only when that changes what is
// decided from it: its first runs are counted, and its average moves only by
// steps of more than a sixteenth of it and of `least` (small moves of a hint
// change nothing), or when it crosses `line`.
static void record_average(BlockProfile *profile, int64_t value, int64_t least, int64_t line) {
    int64_t runs = atomic_load_explicit(&profile->runs, memory_order_relaxed);
    int64_t average = atomic_load_explicit(&profile->average, memory_order_relaxed);
    // Races between threads only blur the average, which is a hint.
    int64_t next = runs == 0 ? value : average + (value - average) / 8;
    int64_t step = next > average ? next - average : average - next;
    int64_t size = average < 0 ? -average : average;
    if (runs == 0 || (step * 16 > size && step * 16 > least) ||
        (next >= line) != (average >= line)) {
        atomic_store_explicit(&profile->average, next, memory_order_relaxed);
    }
    if (runs < 4) {
        atomic_store_explicit(&profile->runs, runs + 1, memory_order_relaxed);
    }
}

static void record_run(BlockProfile *profile, int64_t gain) {
    record_average(profile, gain, WORTH_SPLITTING, WORTH_SPLITTING);
}

// The most a run of a block could have gained from the pool, given the work
// of each node: all of it, less the longest chain of nodes that wait for
// each other. A block whose nodes form one chain gains nothing, however
// long. `scratch` holds a number per node.
static int64_t parallel_gain(const BlockInfo *info, const int64_t *work, int64_t *scratch) {
    int32_t count = info->node_count;
    int64_t total = 0;
    int64_t longest = 0;
    for (int32_t node = 0; node < count; node++) {
        scratch[node] = 0;  // when the node could start at the earliest
    }
    for (int32_t node = 0; node < count; node++) {
        int64_t finish = scratch[node] + work[node];
        total += work[node];
        if (finish > longest) {
            longest = finish;
        }
        const NodeInfo *node_info = &info->nodes[node];
        for (int32_t index = 0; index < node_info->successor_count; index++) {
            int32_t successor = node_info->successors[index].node;
            if (successor <= node) {
                // Not in order (the compiler numbers nodes in order): say
                // the block could gain all of its work.
                return total;
            }
            if (scratch[successor] < finish) {
                scratch[successor] = finish;
            }
        }
    }
    return total - longest;
}

static int32_t run_on_pool(const BlockInfo *info, void *frame);
static int32_t run_in_order(const BlockInfo *info, void *frame);

int32_t destrier_run_block(const BlockInfo *info, void *frame) {
    ensure_pool();
    sharing_check();
    tick++;
    if (should_run_in_parallel(info)) {
        return run_on_pool(info, frame);
    }
    return run_in_order(info, frame);
}

// The order a block's nodes run in on one thread: each statement in source
// order, each followed by the helpers that it was the last thing they waited
// for (and the helpers waiting for those in turn), then the helpers that
// wait for no statement. The edges are the same on every run, so this is
// worked out once per block and kept in its profile; running in order is
// then a loop over the plan. The plan is its length, then that many nodes.
static int32_t *plan_in_order(const BlockInfo *info) {
    int32_t count = info->node_count;
    int32_t statements = info->statement_count;
    int32_t helper_count = count - statements;
    int32_t *waiting = allocate_bytes((size_t)helper_count * sizeof(int32_t) + 1);
    for (int32_t index = 0; index < helper_count; index++) {
        waiting[index] = info->nodes[statements + index].predecessors;
    }
    int64_t capacity = (int64_t)count + 1;
    int32_t *plan = allocate_bytes((size_t)capacity * sizeof(int32_t));
    int64_t length = 0;
    // The nodes whose helpers are still to look at, deepest last.
    int32_t *stack = allocate_bytes((size_t)count * sizeof(int32_t) + 1);
    int32_t *positions = allocate_bytes((size_t)count * sizeof(int32_t) + 1);
    for (int32_t statement = 0; statement <= statements; statement++) {
        int32_t depth = 0;
        if (statement < statements) {
            plan[++length] = statement;
            stack[0] = statement;
            positions[0] = 0;
            depth = 1;
        } else {
            // Helpers waiting for no statement (run without the ones they
            // release, as before).
            for (int32_t index = 0; index < helper_count; index++) {
                if (waiting[index] != -1) {
                    if (length + 1 >= capacity) {
                        capacity *= 2;
                        plan = realloc(plan, (size_t)capacity * sizeof(int32_t));
                        if (plan == NULL) {
                            out_of_memory();
                        }
                    }
                    plan[++length] = statements + index;
                }
            }
        }
        while (depth > 0) {
            const NodeInfo *node_info = &info->nodes[stack[depth - 1]];
            if (positions[depth - 1] == node_info->successor_count) {
                depth--;
                continue;
            }
            int32_t helper = node_info->successors[positions[depth - 1]++].node;
            if (helper < statements || --waiting[helper - statements] != 0) {
                continue;
            }
            waiting[helper - statements] = -1;
            if (length + 1 >= capacity) {
                capacity *= 2;
                plan = realloc(plan, (size_t)capacity * sizeof(int32_t));
                if (plan == NULL) {
                    out_of_memory();
                }
            }
            plan[++length] = helper;
            if (depth < count) {
                stack[depth] = helper;
                positions[depth] = 0;
                depth++;
            }
        }
    }
    plan[0] = (int32_t)length;
    free(stack);
    free(positions);
    free(waiting);
    return plan;
}

// The block's plan, kept in its profile. Only for blocks the compiler made:
// a block the runtime builds (`keyed_run`) has no helpers and needs none.
static const int32_t *in_order_plan(const BlockInfo *info) {
    int32_t *plan = atomic_load_explicit(&info->profile->order, memory_order_acquire);
    if (plan != NULL) {
        return plan;
    }
    plan = plan_in_order(info);
    int32_t *expected = NULL;
    if (!atomic_compare_exchange_strong_explicit(&info->profile->order, &expected, plan,
                                                 memory_order_acq_rel, memory_order_acquire)) {
        // Another thread kept its own, which is the same.
        free(plan);
        plan = expected;
    }
    return plan;
}

// Runs a block's nodes in source order on this thread, returning like
// `run_on_pool`. No node runs elsewhere, so nothing here is shared, and a
// panic in a node goes straight up: the nodes before it are done, and the
// ones after it would be skipped. With more than one thread, one run in 256
// times each node, to learn what the pool could gain; with one thread there
// is nothing to learn, and a run is a loop of calls.
static int32_t run_in_order(const BlockInfo *info, void *frame) {
    if (statistics) {
        atomic_fetch_add(&sequential_blocks, 1);
        atomic_fetch_add(&nodes_run, info->node_count);
        if (node_depth++ == 0) {
            become_busy();
        }
    }
    int32_t count = info->node_count;
    int32_t statements = info->statement_count;
    const NodeInfo *nodes = info->nodes;
    const int32_t *plan = NULL;
    int32_t *own_plan = NULL;
    if (statements < count) {
        if (info->profile != NULL) {
            plan = in_order_plan(info);
        } else {
            plan = own_plan = plan_in_order(info);
        }
    }
    int32_t steps = plan != NULL ? plan[0] : count;
    Block block;
    block.info = info;
    block.frame = frame;
    block.parallel = false;
    int32_t exit = -1;
    bool timed = info->profile != NULL && thread_count > 1 && !serial_thread &&
                 (check_in_order || (tick & 255) == 0);
    check_in_order = false;
    if (!timed) {
        for (int32_t step = 0; step < steps; step++) {
            int32_t node = plan != NULL ? plan[step + 1] : step;
            if (nodes[node].run(frame, &block, node) != 0 && node < statements) {
                exit = node;
                break;
            }
        }
    } else {
        // Two numbers a node: its work, and room for `parallel_gain`.
        // On the stack when small, as a panic leaves without freeing.
        _Alignas(8) char few[256];
        size_t bytes = (size_t)count * 2 * sizeof(int64_t);
        int64_t *work = bytes <= sizeof(few) ? (int64_t *)few : allocate_bytes(bytes);
        memset(work, 0, (size_t)count * sizeof(int64_t));
        int64_t begun = now();
        for (int32_t step = 0; step < steps; step++) {
            int32_t node = plan != NULL ? plan[step + 1] : step;
            int64_t started = now();
            int64_t outer_waited = waited;
            int64_t outer_awaited = awaited_work;
            int32_t result = nodes[node].run(frame, &block, node);
            work[node] = now() - started - (waited - outer_waited) + (awaited_work - outer_awaited);
            if (result != 0 && node < statements) {
                exit = node;
                break;
            }
        }
        int64_t ended = now();
        int64_t gain = parallel_gain(info, work, work + count);
        record_run(info->profile, gain);
        record_depth(info->profile, stack_depth(), gain);
        record_time(&info->profile->order_time, ended - begun);
        if (work != (int64_t *)few) {
            free(work);
        }
    }
    free(own_plan);
    if (statistics && --node_depth == 0) {
        atomic_fetch_sub(&busy_threads, 1);
    }
    return exit;
}

// Runs a block's nodes on the pool and returns the index of the node
// through which the function leaves, or -1 when every node finished. A
// panic in a node is raised again here, once the nodes before it are done.
static int32_t run_on_pool(const BlockInfo *info, void *frame) {
    if (statistics) {
        atomic_fetch_add(&parallel_blocks, 1);
    }
    bool split = running_split;
    running_split = false;
    int32_t count = info->node_count;
    Block block;
    block.info = info;
    block.frame = frame;
    block.parallel = true;
    block.depth = stack_depth();
    block.owner = thread_index;
    block.limit = current_limit;
#ifdef DESTRIER_OBSERVE
    block.trace = trace_current;
#endif
    atomic_init(&block.exit_index, INT32_MAX);
    atomic_init(&block.remaining, count);
    atomic_init(&block.work, 0);
    // Per node: its work and a number for `parallel_gain`, the panic
    // message, the edges it waits for and its status; then per edge.
    size_t node_bytes = (size_t)count * (2 * sizeof(int64_t) + sizeof(char *) +
                                         sizeof(_Atomic int32_t) + sizeof(int8_t));
    size_t bytes = node_bytes + (size_t)info->edge_count * sizeof(_Atomic bool) + 1;
    _Alignas(8) char few[512];
    char *memory = bytes <= sizeof(few) ? few : allocate_bytes(bytes);
    char *next = memory;
    block.node_work = (int64_t *)next;
    next += (size_t)count * 2 * sizeof(int64_t);
    block.panic_messages = (char **)next;
    next += (size_t)count * sizeof(char *);
    block.waiting = (_Atomic int32_t *)next;
    next += (size_t)count * sizeof(_Atomic int32_t);
    block.status = (int8_t *)next;
    block.released = (_Atomic bool *)(memory + node_bytes);
    for (int32_t node = 0; node < count; node++) {
        block.node_work[node] = 0;
        block.panic_messages[node] = NULL;
        atomic_init(&block.waiting[node], info->nodes[node].predecessors);
    }
    for (int32_t edge = 0; edge < info->edge_count; edge++) {
        atomic_init(&block.released[edge], false);
    }

    // Other threads may touch objects from now on (see `destrier_sharing`).
    sharing_begin();
    // Pushed last to first, so this thread takes them in source order and
    // other threads steal from the end.
    for (int32_t node = count - 1; node >= 0; node--) {
        if (info->nodes[node].predecessors == 0) {
            push_task(&block, node, false);
        }
    }
    int64_t started = now();
    // Waiting for the parts of a split statement, this thread runs only
    // nodes as deep as them: a shallower node (another item of a `map`
    // around the recursion, say) could keep it long after its own block is
    // done, holding up whatever waits for the statement.
    help_until_done(&block.remaining, false, split ? block.depth : INT64_MIN);
    sharing_end();
    int64_t taken = now() - started;
    waited += taken;
    awaited_work += atomic_load_explicit(&block.work, memory_order_relaxed);
    if (info->profile != NULL) {
        int64_t gain = parallel_gain(info, block.node_work, block.node_work + count);
        // Only the first runs, and those showing less than was thought: see
        // `WORTH_CHECKING`.
        int64_t average = atomic_load_explicit(&info->profile->average, memory_order_relaxed);
        if (gain < average || average >= WORTH_CHECKING ||
            atomic_load_explicit(&info->profile->runs, memory_order_relaxed) < 4) {
            record_run(info->profile, gain);
        }
        record_depth(info->profile, block.depth, gain);
        if (!split && average < WORTH_CHECKING) {
            record_time(&info->profile->pool_time, taken);
        }
    }

    int32_t winner = atomic_load(&block.exit_index);
    char *raised = NULL;
    for (int32_t node = 0; node < count; node++) {
        if (node == winner && block.status[node] == NODE_PANICKED) {
            raised = block.panic_messages[node];
        } else {
            free(block.panic_messages[node]);
        }
    }
    if (memory != few) {
        free(memory);
    }
    if (raised != NULL) {
        raise_panic(raised);
    }
    return winner == INT32_MAX ? -1 : winner;
}

// ----- The first of several to finish -------------------------------------------
//
// `destrier_first_finished` runs each function of a list on a thread of its
// own, waits for the first to finish or for the time limit, and gives a list
// of that one result, or an empty one past the limit. It never waits for the
// others: what an effect already started does goes on behind the program, on
// its thread, which ends once that effect is done. Such a thread has a slot
// of the pool while one is free, so that the blocks of its work use the pool;
// without one (or for a server's handler), they run in order.
//
// Inside `atomic`, effects belong to the group of the thread that opened it.
// There the functions run on that thread, one after the other until one
// finishes, and the limit is looked at before each effect. A page has one
// thread, and does the same.

typedef struct Race {
    pthread_mutex_t lock;
    pthread_cond_t changed;
    int32_t holders;    // threads and the caller, under `lock`
    bool wanted;        // the caller still waits
    bool finished;
    List *result;       // of the one that finished, or NULL when it panicked
    char *panic;
    const TypeInfo *info;
} Race;

typedef struct Racer {
    Race *race;
    Closure *work;
    Adapter0 adapter;
    Limit *limit;
    int slot;     // of the pool, or 0
    bool serial;  // its blocks run in order
#ifdef DESTRIER_OBSERVE
    // A copy: the work may outlive the span it was started in.
    TraceContext trace;
    bool traced;
#endif
} Racer;

static pthread_mutex_t guest_lock = PTHREAD_MUTEX_INITIALIZER;
static bool guest_used[MOST_GUESTS];

static Limit *limit_begin(Limit *outer) {
    Limit *limit = allocate_bytes(sizeof(Limit));
    limit->outer = outer;
    atomic_init(&limit->holders, 1);
    atomic_init(&limit->over, false);
    limit->deadline = INT64_MAX;
    if (outer != NULL) {
        atomic_fetch_add(&outer->holders, 1);
    }
    return limit;
}

static void limit_end(Limit *limit) {
    while (limit != NULL && atomic_fetch_sub(&limit->holders, 1) == 1) {
        Limit *outer = limit->outer;
        free(limit);
        limit = outer;
    }
}

// Runs `work` under `limit`: a list of its result, or NULL with the message
// it left with in `panic`.
static List *limit_run(Closure *work, Adapter0 adapter, const TypeInfo *info, Limit *limit,
                       char **panic) {
    List *result = destrier_list_new(info, 1);
    result->length = 0;
    Limit *outer = current_limit;
#ifdef DESTRIER_WEB
    current_limit = limit;
    adapter(work, result->data);
    current_limit = outer;
    result->length = 1;
    *panic = NULL;
    return result;
#else
    Group *group = current_group;
    Boundary here;
    here.outer = boundary;
    here.stays = stays_here;
    if (sigsetjmp(here.jump, 0) == 0) {
        boundary = &here;
        current_limit = limit;
        adapter(work, result->data);
        current_limit = outer;
        boundary = here.outer;
        result->length = 1;
        return result;
    }
    boundary = here.outer;
    current_limit = outer;
    // What it held is not given back, as after any panic.
    atomic_store(&limit_left, true);
    while (current_group != group) {
        destrier_atomic_abort();
    }
    draining = false;
    pending_count = 0;
    *panic = panic_message;
    panic_message = NULL;
    destrier_release(result);
    return NULL;
#endif
}

static List *limit_in_order(List *works, Adapter0 adapter, const TypeInfo *info,
                            int64_t deadline) {
    Limit *limit = limit_begin(current_limit);
    limit->deadline = deadline;
    char *panic = NULL;
    List *result =
        limit_run(((Closure **)works->data)[0], adapter, info, limit, &panic);
    bool late = now() >= deadline;
    limit_end(limit);
    if (result == NULL && !(is_limit(panic) && !limit_over(current_limit))) {
        destrier_release(works);
        raise_panic(panic);
    }
    if (result == NULL || late) {
        free(panic);
        destrier_release(result);
        result = destrier_list_new(info, 0);
    }
    destrier_release(works);
    return result;
}

#ifndef DESTRIER_WEB
static void race_leave(Race *race) {
    // Called with the lock.
    bool last = --race->holders == 0;
    pthread_mutex_unlock(&race->lock);
    if (last) {
        pthread_mutex_destroy(&race->lock);
        pthread_cond_destroy(&race->changed);
        free(race);
    }
}

// A slot of the pool for a thread about to start, or 0.
static int guest_enter(void) {
    int slot = 0;
    pthread_mutex_lock(&guest_lock);
    for (int index = 0; index < MOST_GUESTS && slot == 0; index++) {
        if (!guest_used[index]) {
            guest_used[index] = true;
            slot = first_guest + index;
            if (slot >= slot_count) {
                slot_count = slot + 1;
            }
        }
    }
    pthread_mutex_unlock(&guest_lock);
    return slot;
}

static void guest_leave(int slot) {
    if (slot != 0) {
        pthread_mutex_lock(&guest_lock);
        guest_used[slot - first_guest] = false;
        pthread_mutex_unlock(&guest_lock);
    }
}

static void *racer_main(void *argument) {
    Racer *racer = argument;
    Race *race = racer->race;
    thread_index = racer->slot;
    serial_thread = racer->serial || racer->slot == 0;
#ifdef DESTRIER_OBSERVE
    trace_current = racer->traced ? &racer->trace : NULL;
#endif
    prepare_thread_stack();
    if (!serial_thread) {
        atomic_fetch_add(&running_threads, 1);
    }
    char *panic = NULL;
    List *result = limit_run(racer->work, racer->adapter, race->info, racer->limit, &panic);
    destrier_release(racer->work);
    if (serial_thread) {
        // Before the caller, and the program, may go on.
        serial_thread_end();
    }
    pthread_mutex_lock(&race->lock);
    if (race->wanted && !race->finished) {
        race->finished = true;
        race->result = result;
        race->panic = panic;
        result = NULL;
        panic = NULL;
        pthread_cond_signal(&race->changed);
    }
    race_leave(race);
    destrier_release(result);
    free(panic);
    limit_end(racer->limit);
    if (serial_thread) {
        serial_thread_end();
    } else {
        atomic_fetch_sub(&running_threads, 1);
    }
    guest_leave(racer->slot);
    free(racer);
    return NULL;
}

// Waits for `changed` until `deadline` (`now()`); false once it passed.
static bool race_wait(Race *race, int64_t deadline) {
    if (deadline == INT64_MAX) {
        pthread_cond_wait(&race->changed, &race->lock);
        return true;
    }
    int64_t left = deadline - now();
    if (left <= 0) {
        return false;
    }
    struct timespec until;
    clock_gettime(CLOCK_REALTIME, &until);
    // In steps, as the system's clock may be set meanwhile.
    int64_t step = left < 1000000000 ? left : 1000000000;
    until.tv_nsec += (long)(step % 1000000000);
    until.tv_sec += (time_t)(step / 1000000000 + until.tv_nsec / 1000000000);
    until.tv_nsec %= 1000000000;
    pthread_cond_timedwait(&race->changed, &race->lock, &until);
    return true;
}
#endif

// `measure(work)`: calls the one function of `works` once, or, when `dst
// bench` runs the program, again and again: it then writes how many calls
// took how many nanoseconds, a sample a line.
void destrier_measured(List *works, Adapter0 adapter, const TypeInfo *info) {
    enum { SAMPLES = 60 };
    const int64_t millisecond = 1000000;
    Closure *work = ((Closure **)works->data)[0];
    char *result = calloc(1, (size_t)info->size + 16);
    const char *path = getenv("DESTRIER_BENCHMARK_REPORT");
    if (path == NULL) {
        adapter(work, result);
        slot_release(info, result);
        free(result);
        return;
    }
    int64_t calls = 1, measured = 0;
    int64_t took[SAMPLES], begun = now();
    // Warm up for a tenth of a second at least, making samples longer until
    // each takes ten milliseconds; then for a second, ten samples at least.
    bool warm = false;
    while (measured < SAMPLES && (measured < 10 || now() - begun < 1000 * millisecond)) {
        int64_t start = now();
        for (int64_t call = 0; call < calls; call++) {
            adapter(work, result);
            slot_release(info, result);
        }
        int64_t end = now(), time = end - start > 0 ? end - start : 1;
        if (warm) {
            took[measured++] = time;
            continue;
        }
        if (time < 10 * millisecond) {
            int64_t wanted = calls * (12 * millisecond) / time + 1;
            calls = wanted < calls * 10 ? wanted : calls * 10;
        } else if (end - begun >= 100 * millisecond) {
            warm = true;
            begun = end;
        }
    }
    free(result);
    FILE *report = fopen(path, "w");
    if (report != NULL) {
        for (int64_t sample = 0; sample < measured; sample++) {
            fprintf(report, "%" PRId64 " %" PRId64 "\n", calls, took[sample]);
        }
        fclose(report);
    }
}

// Takes `works`, a list of functions. `limit_word`: nanoseconds, or below
// zero for no limit.
List *destrier_first_finished(List *works, int64_t limit_word, Adapter0 adapter,
                              const TypeInfo *info) {
    if (works->length == 0) {
        destrier_release(works);
        destrier_panic_text("`first_of` was given nothing to run");
    }
    int64_t deadline = INT64_MAX;
    if (is_small(limit_word) && limit_word >= 0) {
        int64_t moment = now();
        int64_t limit = limit_word >> 1;
        deadline = limit < INT64_MAX - moment ? moment + limit : INT64_MAX;
    }
#ifdef DESTRIER_WEB
    return limit_in_order(works, adapter, info, deadline);
#else
    if (in_atomic_group()) {
        return limit_in_order(works, adapter, info, deadline);
    }
    ensure_pool();
    destrier_sharing_forever();
    int64_t count = works->length;
    Race *race = allocate_bytes(sizeof(Race));
    memset(race, 0, sizeof(Race));
    pthread_mutex_init(&race->lock, NULL);
    pthread_cond_init(&race->changed, NULL);
    race->holders = 1;
    race->wanted = true;
    race->info = info;
    Limit *limit = limit_begin(current_limit);
    limit->deadline = deadline;
    pthread_attr_t attributes;
    pthread_attr_init(&attributes);
    pthread_attr_setdetachstate(&attributes, PTHREAD_CREATE_DETACHED);
    pthread_attr_setstacksize(&attributes, (size_t)256 * 1024 * 1024);
    bool started = true;
    for (int64_t index = 0; index < count && started; index++) {
        Racer *racer = allocate_bytes(sizeof(Racer));
        racer->race = race;
        racer->work = ((Closure **)works->data)[index];
        destrier_retain(racer->work);
        racer->adapter = adapter;
        racer->limit = limit;
#ifdef DESTRIER_OBSERVE
        racer->traced = trace_current != NULL;
        if (racer->traced) {
            racer->trace = *trace_current;
            racer->trace.route = NULL;
        }
#endif
        atomic_fetch_add(&limit->holders, 1);
        racer->serial = serial_thread || stays_here > 0;
        racer->slot = racer->serial ? 0 : guest_enter();
        pthread_mutex_lock(&race->lock);
        race->holders++;
        pthread_mutex_unlock(&race->lock);
        pthread_t thread;
        if (pthread_create(&thread, &attributes, racer_main, racer) != 0) {
            started = index > 0;
            pthread_mutex_lock(&race->lock);
            race->holders--;
            pthread_mutex_unlock(&race->lock);
            destrier_release(racer->work);
            limit_end(limit);
            guest_leave(racer->slot);
            free(racer);
            break;
        }
    }
    pthread_attr_destroy(&attributes);
    if (!started) {
        limit_end(limit);
        pthread_mutex_lock(&race->lock);
        race_leave(race);
        destrier_release(works);
        destrier_panic_text("the system gave no thread for `within` or `first_of`");
    }
    destrier_release(works);
    int64_t waiting = now();
    pthread_mutex_lock(&race->lock);
    while (!race->finished && race_wait(race, deadline)) {
    }
    race->wanted = false;
    List *result = race->result;
    char *panic = race->panic;
    bool finished = race->finished;
    if (!finished) {
        // Something of it goes on, and holds what it holds.
        atomic_store(&limit_left, true);
    }
    if (race->holders > 1) {
        atomic_store(&limit_left, true);
    }
    race_leave(race);
    waited += now() - waiting;
    atomic_store_explicit(&limit->over, true, memory_order_release);
    limit_end(limit);
    if (panic != NULL && !(is_limit(panic) && !limit_over(current_limit))) {
        raise_panic(panic);
    }
    free(panic);
    return result != NULL ? result : destrier_list_new(info, 0);
#endif
}

// Called by a node once it has chosen a branch that does not act on the
// targets of these edges: the nodes waiting for it on them may start now.
void destrier_release_edges(Block *block, int32_t node, const Successor *successors, int32_t count) {
    (void)node;
    if (!block->parallel) {
        return;
    }
    for (int32_t index = 0; index < count; index++) {
        // The node goes on running: wake a thread for what it releases.
        if (release_edge(block, successors[index], true) && statistics) {
            atomic_fetch_add(&edges_dropped, 1);
        }
    }
}

// Lexically normalizes a path the way the compiler normalizes literal paths
// (`normalize_path` in graph.rs): drops `.` and empty parts, resolves `..`
// against the part before it, and makes a relative path absolute against
// the working directory. Symbolic links are not followed.
static char *normalized_path(const char *path) {
    char *joined;
    if (path[0] == '/') {
        joined = strdup(path);
    } else {
        char *directory = getcwd(NULL, 0);
        if (directory == NULL) {
            directory = strdup(".");
        }
        size_t length = strlen(directory) + strlen(path) + 2;
        joined = allocate_bytes(length);
        snprintf(joined, length, "%s/%s", directory, path);
        free(directory);
    }
    size_t length = strlen(joined);
    char *result = allocate_bytes(length + 2);
    size_t used = 0;  // `result` holds "/a/b" without a trailing slash
    char *part = joined;
    while (*part != '\0') {
        while (*part == '/') {
            part++;
        }
        char *end = part;
        while (*end != '\0' && *end != '/') {
            end++;
        }
        size_t size = (size_t)(end - part);
        if (size == 0 || (size == 1 && part[0] == '.')) {
            // nothing
        } else if (size == 2 && part[0] == '.' && part[1] == '.') {
            while (used > 0 && result[used - 1] != '/') {
                used--;
            }
            if (used > 0) {
                used--;  // the slash before the removed part
            }
        } else {
            result[used++] = '/';
            memcpy(result + used, part, size);
            used += size;
        }
        part = end;
    }
    if (used == 0) {
        result[used++] = '/';
    }
    result[used] = '\0';
    free(joined);
    return result;
}

// Whether the normalized path `inner` is inside the normalized folder `outer`.
static bool path_inside(const char *inner, const char *outer) {
    size_t length = strlen(outer);
    if (strcmp(outer, "/") == 0) {
        return strcmp(inner, "/") != 0;
    }
    return strncmp(inner, outer, length) == 0 && inner[length] == '/';
}

// Whether two paths name the same file, for a `maybe` edge between two
// effects on files whose paths are only known at run time.
bool destrier_same_file(const String *first, const String *second) {
    if (first->length == second->length && memcmp(first->bytes, second->bytes, (size_t)first->length) == 0) {
        return true;
    }
    char *a = normalized_path(first->bytes);
    char *b = normalized_path(second->bytes);
    // A folder and a file in it count as the same target.
    bool same = strcmp(a, b) == 0 || path_inside(a, b) || path_inside(b, a);
    free(a);
    free(b);
    return same;
}

// ----- Collections on the pool -----------------------------------------------
//
// `map` and `filter` with a function the compiler knows to be pure (given a
// profile) call it on many elements at once. Each element's call catches its
// own panic, which is raised when the element is reached in order, so a
// program sees the same panic as when the calls run one by one. Generators
// whose values are pure all the way to their source compute them ahead in
// batches; the batches grow up to 1024 values.

typedef struct Batch {
    Closure *function;
    void *adapter;
    char *arguments;  // moved into the calls, or borrowed when `copied` is set
    int64_t argument_size;
    char *results;
    int64_t result_size;
    int64_t count;
    int64_t chunk;
    // Per element: the message of its panic, or NULL. NULL until a call
    // panics when no array was given (a million elements made it 8 MB).
    _Atomic(char **) panics;
    // When set, each call gets a retained copy of its argument, made by the
    // thread running it (the elements of a list stay in the list).
    const TypeInfo *copied;
    // When set, the calls of a chunk run as one loop (see `Bulk`).
    Bulk bulk;
} Batch;

static char **no_panics(int64_t count);

static void batch_panicked(Batch *batch, int64_t index, char *message) {
    char **panics = atomic_load(&batch->panics);
    if (panics == NULL) {
        char **fresh = no_panics(batch->count);
        if (atomic_compare_exchange_strong(&batch->panics, &panics, fresh)) {
            panics = fresh;
        } else {
            free(fresh);
        }
    }
    panics[index] = message;
}

// Runs the calls of one chunk. One jump point serves the whole chunk: a
// panic records its message at the element that raised it and the calls go
// on from the next element (a jump point per call cost more than the call
// in a `map` over a short function).
static int32_t batch_chunk(void *frame, Block *block, int32_t node) {
    (void)block;
    Batch *batch = frame;
    int64_t first = (int64_t)node * batch->chunk;
    int64_t last = first + batch->chunk < batch->count ? first + batch->chunk : batch->count;
    Adapter1 adapter = (Adapter1)batch->adapter;
    const TypeInfo *copied = batch->copied;
    int64_t size = batch->argument_size;
    _Alignas(16) char copy[size > 0 ? size : 1];
    volatile int64_t next = first;  // read again after a panic jumps back
    Boundary here;
    here.outer = boundary;
    here.stays = stays_here;
    while (next < last) {
        if (sigsetjmp(here.jump, 0) == 0) {
            boundary = &here;
            if (batch->bulk != NULL) {
                batch->bulk(batch->function, batch->arguments, size, batch->results,
                            batch->result_size, next, last, &next, copied != NULL);
                next = last;
                continue;
            }
            for (int64_t index = next; index < last; index++) {
                next = index;
                char *argument = batch->arguments + index * size;
                if (copied != NULL) {
                    memcpy(copy, argument, (size_t)size);
                    if (copied->retain != NULL) {
                        copied->retain(copy);
                    }
                    argument = copy;
                }
                adapter(batch->function, argument, batch->results + index * batch->result_size);
            }
            next = last;
        } else {
            batch_panicked(batch, next, panic_message);
            panic_message = NULL;
            next = next + 1;
        }
    }
    boundary = here.outer;
    return 0;
}

// Whether this thread's blocks and batches can only run here: the pool has
// one thread, or the thread is outside it. Then nothing is timed, and a
// `map` or `filter` over a list is a plain loop.
static inline bool runs_alone(void) {
    ensure_pool();
    sharing_check();
    return thread_count <= 1 || serial_thread || stays_here > 0;
}

// Below this many nanoseconds of work in its calls, a batch runs on the
// calling thread. Higher than for blocks: a batch is handed out again each
// time a generator refills, and a batch of 1024 calls of 25 to 30 ns each
// (a `for` over a range calling a short function) ran slower on the pool
// than alone.
#define BATCH_WORTH_SPLITTING (4 * WORTH_SPLITTING)

// ----- Calls that slow each other down ----------------------------------------
//
// Calls that count references to the same few objects, or write the same
// cache line in another way, can take longer on four threads than one after
// the other, and measured on the pool they only look like more work. So a
// `map` or a `fold` first runs two of its parts alone and some on every
// thread: when even the fastest of those took nearly as many times longer as
// there are threads, the rest runs here, and so do the next runs (one in 64
// tries again).

#define CROWDED 1
#define PART_TELLS 500000

static _Thread_local uint32_t crowd_tick;

static bool stays_crowded(BlockProfile *profile) {
    return atomic_load_explicit(&profile->depth_limit, memory_order_relaxed) == CROWDED &&
           (++crowd_tick & 63) != 0;
}

// Whether this run on the pool finds out: the first, one trying again, and
// one in 256.
static bool crowding_unknown(BlockProfile *profile) {
    return atomic_load_explicit(&profile->runs, memory_order_relaxed) == 0 ||
           atomic_load_explicit(&profile->depth_limit, memory_order_relaxed) == CROWDED ||
           (++crowd_tick & 255) == 0;
}

// How many parts to cut `count` calls in: more for a run that finds out, as
// the two run alone are work the other threads wait for.
static int64_t parts_of(int64_t count, BlockProfile *profile, int64_t most) {
    int64_t parts = (int64_t)thread_count * (crowding_unknown(profile) ? 32 : 4);
    if (parts > most) {
        parts = most;
    }
    return parts < count ? parts : count;
}

typedef struct Parts {
    NodeFunction run;
    void *frame;
    const int32_t *which;  // the part each node runs
    int64_t *times;        // of each part, in nanoseconds
} Parts;

static int32_t run_part(void *frame, Block *block, int32_t node) {
    Parts *parts = frame;
    int32_t part = parts->which[node];
    int64_t started = now();
    parts->run(parts->frame, block, part);
    parts->times[part] = now() - started;
    return 0;
}

static void run_parts(Parts *parts, int64_t count) {
    if (count == 0) {
        return;
    }
    NodeInfo *nodes = allocate_bytes((size_t)count * sizeof(NodeInfo));
    for (int64_t index = 0; index < count; index++) {
        nodes[index] = (NodeInfo){run_part, 0, 0, NULL};
    }
    BlockInfo info = {(int32_t)count, 0, nodes, NULL, (int32_t)count};
    run_on_pool(&info, parts);
    free(nodes);
}

// Runs `count` parts, each by `run(frame, block, part)`, which never leaves
// by a panic.
static void run_chunks(NodeFunction run, void *frame, int64_t count, BlockProfile *profile) {
    int32_t *which = allocate_bytes((size_t)count * sizeof(int32_t));
    int64_t *times = allocate_bytes((size_t)count * sizeof(int64_t));
    Parts parts = {run, frame, which, times};
    int64_t together = (int64_t)thread_count * 4;
    if (count < together * 2) {
        for (int64_t index = 0; index < count; index++) {
            which[index] = (int32_t)index;
        }
        run_parts(&parts, count);
        free(which);
        free(times);
        return;
    }
    // The parts run alone are apart from each other, as calls may grow
    // longer along a list.
    int32_t first = (int32_t)(count / 3);
    int32_t second = (int32_t)(2 * count / 3);
    int64_t left = 0;
    for (int32_t index = 0; index < count; index++) {
        if (index != first && index != second) {
            which[left++] = index;
        }
    }
    int32_t alone[2] = {first, second};
    Parts pair = {run, frame, alone, times};
    sharing_check();
    stays_here++;
    run_part(&pair, NULL, 0);
    run_part(&pair, NULL, 1);
    stays_here--;
    int64_t longest = times[first] > times[second] ? times[first] : times[second];
    // One part for each thread tells enough once a part takes far longer
    // than waking a thread: calls that slow each other down may take ten
    // times as long, and the parts tried would then cost as much as all the
    // others alone.
    if (longest >= PART_TELLS) {
        together = thread_count;
    }
    run_parts(&parts, together);
    int64_t fastest = INT64_MAX;
    for (int64_t index = 0; index < together; index++) {
        if (times[which[index]] < fastest) {
            fastest = times[which[index]];
        }
    }
    bool crowded = longest >= WORTH_SPLITTING / 4 && fastest * 5 > longest * thread_count * 4;
    int64_t limit = crowded ? CROWDED : 0;
    if (atomic_load_explicit(&profile->depth_limit, memory_order_relaxed) != limit) {
        atomic_store_explicit(&profile->depth_limit, limit, memory_order_relaxed);
    }
    parts.which = which + together;
    if (crowded) {
        stays_here++;
        for (int64_t index = 0; index < left - together; index++) {
            sharing_check();
            run_part(&parts, NULL, (int32_t)index);
        }
        stays_here--;
    } else {
        run_parts(&parts, left - together);
    }
    free(which);
    free(times);
}

// Whether `count` calls whose profile holds the average work of one call
// should run on the pool: the pool has room, and their first runs, or
// enough work in all.
static bool batch_wanted(BlockProfile *profile, int64_t count) {
    if (count < 2 || runs_alone() ||
        atomic_load_explicit(&queued, memory_order_relaxed) >= thread_count ||
        stays_crowded(profile)) {
        return false;
    }
    int64_t runs = atomic_load_explicit(&profile->runs, memory_order_relaxed);
    int64_t average = atomic_load_explicit(&profile->average, memory_order_relaxed);
    return runs < 4 || average * count >= BATCH_WORTH_SPLITTING;
}

// Runs the calls of a batch, on the pool when the calls are long enough.
// The profile holds the average work of one call.
static void run_batch(Batch *batch, BlockProfile *profile) {
    ensure_pool();
    if (runs_alone()) {
        // Nothing to learn: the calls run here whatever they cost.
        batch->chunk = batch->count;
        batch_chunk(batch, NULL, 0);
        return;
    }
    bool parallel = batch_wanted(profile, batch->count);
    int64_t started = now();
    int64_t outer_waited = waited;
    int64_t outer_awaited = awaited_work;
    if (parallel) {
        int64_t chunks = parts_of(batch->count, profile, batch->count);
        batch->chunk = (batch->count + chunks - 1) / chunks;
        chunks = (batch->count + batch->chunk - 1) / batch->chunk;
        run_chunks(batch_chunk, batch, chunks, profile);
    } else {
        batch->chunk = batch->count;
        batch_chunk(batch, NULL, 0);
    }
    // The work of the calls, not the time they took: on the pool they
    // overlap, and the time would make them look shorter than they are.
    int64_t work = now() - started - (waited - outer_waited) + (awaited_work - outer_awaited);
    record_average(profile, work / batch->count, 0, BATCH_WORTH_SPLITTING / batch->count);
}

// Raises the first panic of a batch, after freeing the other messages.
// Raises the first panic of a batch whose panics array it made, after
// freeing the array and the other messages.
static void raise_first_panic(Batch *batch) {
    char **panics = atomic_load(&batch->panics);
    if (panics == NULL) {
        return;
    }
    char *first = NULL;
    for (int64_t index = 0; index < batch->count; index++) {
        if (panics[index] == NULL) {
            continue;
        }
        if (first == NULL) {
            first = panics[index];
        } else {
            free(panics[index]);
        }
    }
    free(panics);
    raise_panic(first);
}

// Copies of a list's elements, each retained, to move into calls.
static char *retained_copies(List *list) {
    int64_t size = list->element->size;
    char *copies = allocate_bytes((size_t)(list->length * size) + 1);
    memcpy(copies, list->data, (size_t)(list->length * size));
    if (list->element->retain != NULL) {
        for (int64_t index = 0; index < list->length; index++) {
            slot_retain(list->element, copies + index * size);
        }
    }
    return copies;
}

static char **no_panics(int64_t count) {
    char **panics = calloc((size_t)count + 1, sizeof(char *));
    if (panics == NULL) {
        out_of_memory();
    }
    return panics;
}

// See `destrier_generator_to_list`.
static List *mapped_range_to_list(Mapped *mapped, int64_t first, int64_t count) {
    const TypeInfo *element = mapped->generator.element;
    List *list = destrier_list_new(element, count);
    list->length = 0;
    int64_t window = count < 65536 ? count : 65536;
    int64_t *arguments = allocate_bytes((size_t)window * sizeof(int64_t));
    for (int64_t done = 0; done < count;) {
        int64_t size = count - done < window ? count - done : window;
        for (int64_t index = 0; index < size; index++) {
            arguments[index] = small_word(first + done + index);
        }
        Batch batch = {mapped->function, mapped->adapter, (char *)arguments, sizeof(int64_t),
                       list->data + done * element->size, element->size, size, 0,
                       no_panics(size), NULL, mapped->bulk};
        run_batch(&batch, mapped->profile);
        for (int64_t index = 0; index < size; index++) {
            if (batch.panics[index] == NULL) {
                continue;
            }
            // As the values are handed out in order: those before the
            // panic are in the list, those after it are dropped.
            list->length = done + index;
            for (int64_t later = index + 1; later < size; later++) {
                if (batch.panics[later] != NULL) {
                    free(batch.panics[later]);
                    batch.panics[later] = NULL;
                } else if (element->release != NULL) {
                    element->release(list->data + (done + later) * element->size);
                }
            }
            char *message = batch.panics[index];
            free(batch.panics);
            free(arguments);
            destrier_release(list);
            raise_panic(message);
        }
        free(batch.panics);
        done += size;
        list->length = done;
    }
    free(arguments);
    return list;
}

// ----- Folds on the pool ------------------------------------------------------
//
// A `fold` whose function adds (or multiplies) a pure value of each item to
// the total, `total + f(item)` on `Int`, can fold parts of its items apart
// and add the parts' totals at the end: the result is the same number, as
// `+` and `*` on `Int` never round and do not care about grouping or order
// (see src/codegen/fold.rs). The compiler asks `destrier_fold_chunks` how
// many parts to make; for more than one, it calls `destrier_fold_run` with a
// function folding one part, starting from `0` (or `1`), into `out`.

typedef void (*FoldChunk)(void *frame, int64_t chunk, void *out);

typedef struct FoldRun {
    void *frame;
    FoldChunk chunk;
    char *partials;
    int64_t size;
    char **panics;  // per part: the message of its panic, or NULL
} FoldRun;

static int32_t fold_chunk_node(void *frame, Block *block, int32_t node) {
    (void)block;
    FoldRun *run = frame;
    Boundary here;
    here.outer = boundary;
    here.stays = stays_here;
    if (sigsetjmp(here.jump, 0) == 0) {
        boundary = &here;
        run->chunk(run->frame, node, run->partials + (int64_t)node * run->size);
    } else {
        run->panics[node] = panic_message;
        panic_message = NULL;
    }
    boundary = here.outer;
    return 0;
}

// The most parts a fold is cut into.
#define FOLD_MOST_CHUNKS 256

// How many parts to fold `count` items in: 1 (fold them in order) unless
// the pool has room and the fold's past runs held enough work per item
// (the profile holds the average work of one item, as for `map`).
int64_t destrier_fold_chunks(int64_t count, BlockProfile *profile) {
    if (count < 2) {
        return 1;
    }
    ensure_pool();
    if (thread_count <= 1 || serial_thread || stays_here > 0 ||
        atomic_load_explicit(&queued, memory_order_relaxed) >= thread_count ||
        in_atomic_group() || stays_crowded(profile)) {
        return 1;
    }
    int64_t runs = atomic_load_explicit(&profile->runs, memory_order_relaxed);
    int64_t average = atomic_load_explicit(&profile->average, memory_order_relaxed);
    if (runs >= 4 && average * count < BATCH_WORTH_SPLITTING) {
        return 1;
    }
    return parts_of(count, profile, FOLD_MOST_CHUNKS);
}

// Folds `chunks` parts of `count` items on the pool, each part's total
// (owned, of type `total`) stored in the buffer this returns, in order of
// the parts; `destrier_fold_free` frees the buffer. A panic in a part is
// raised once all parts are done: the first part's that panicked, which is
// the panic of the first item that panics, as in order.
void *destrier_fold_run(void *frame, int64_t chunks, FoldChunk chunk, BlockProfile *profile,
                        int64_t count, const TypeInfo *total) {
    ensure_pool();
    char *partials = allocate_bytes((size_t)(chunks * total->size) + 1);
    FoldRun run = {frame, chunk, partials, total->size, no_panics(chunks)};
    int64_t started = now();
    int64_t outer_waited = waited;
    int64_t outer_awaited = awaited_work;
    run_chunks(fold_chunk_node, &run, chunks, profile);
    int64_t work = now() - started - (waited - outer_waited) + (awaited_work - outer_awaited);
    record_average(profile, work / count, 0, BATCH_WORTH_SPLITTING / count);
    char *first = NULL;
    for (int64_t index = 0; index < chunks; index++) {
        if (run.panics[index] == NULL) {
            continue;
        }
        if (first == NULL) {
            first = run.panics[index];
        } else {
            free(run.panics[index]);
        }
    }
    if (first != NULL) {
        for (int64_t index = 0; index < chunks; index++) {
            if (run.panics[index] == NULL && total->release != NULL) {
                total->release(partials + index * total->size);
            }
        }
        free(run.panics);
        free(partials);
        raise_panic(first);
    }
    free(run.panics);
    return partials;
}

void destrier_fold_free(void *partials) {
    free(partials);
}

// A `map` or `filter` over a list that stays on this thread is a plain
// loop, like on one thread: setting up a batch (copies of the elements, a
// slot for each one's panic) cost more than the calls of a short function.
// One such loop in 16 per thread is timed, so that the profile learns when
// the calls grow worth the pool.
static _Thread_local uint32_t list_loops;

typedef struct LoopTiming {
    int64_t started;
    int64_t waited;
    int64_t awaited;
} LoopTiming;

static inline bool loop_timed(LoopTiming *timing) {
    if ((++list_loops & 15) != 0) {
        return false;
    }
    timing->started = now();
    timing->waited = waited;
    timing->awaited = awaited_work;
    return true;
}

static void loop_record(LoopTiming *timing, BlockProfile *profile, int64_t count) {
    int64_t work = now() - timing->started - (waited - timing->waited) +
                   (awaited_work - timing->awaited);
    record_average(profile, work / count, 0, BATCH_WORTH_SPLITTING / count);
}

// `profile` is NULL unless the compiler knows the function is pure.
static List *list_map(List *list, Closure *function, Adapter1 adapter, const TypeInfo *result,
                      BlockProfile *profile, Bulk bulk) {
    if (profile == NULL || list->length < 2 || runs_alone()) {
        return list_map_in_order(list, function, adapter, result, bulk);
    }
    if (!batch_wanted(profile, list->length)) {
        LoopTiming timing;
        bool timed = loop_timed(&timing);
        List *mapped = list_map_in_order(list, function, adapter, result, bulk);
        if (timed) {
            loop_record(&timing, profile, list->length);
        }
        return mapped;
    }
    List *mapped = destrier_list_new(result, list->length);
    memset(mapped->data, 0, (size_t)(list->length * result->size));
    Batch batch = {function,     (void *)adapter, list->data,   list->element->size,
                   mapped->data, result->size,    list->length, 0,
                   NULL,         list->element,   bulk};
    run_batch(&batch, profile);
    raise_first_panic(&batch);
    return mapped;
}

List *destrier_list_map(List *list, Closure *function, Adapter1 adapter, const TypeInfo *result,
                        BlockProfile *profile) {
    return list_map(list, function, adapter, result, profile, NULL);
}

// `map` over a named function, whose calls the compiler gave as one loop.
List *destrier_list_map_bulk(List *list, Closure *function, Adapter1 adapter,
                             const TypeInfo *result, BlockProfile *profile, Bulk bulk) {
    return list_map(list, function, adapter, result, profile, bulk);
}

// Whether each element of `list` passes the test: on the pool when the
// calls are worth it.
static bool *list_passing(List *list, Closure *function, Adapter1 adapter, BlockProfile *profile,
                          Bulk bulk) {
    int64_t size = list->element->size;
    if (profile == NULL || list->length < 2 || runs_alone() ||
        !batch_wanted(profile, list->length)) {
        LoopTiming timing;
        bool timed = profile != NULL && list->length >= 2 && !runs_alone() && loop_timed(&timing);
        bool *keep = allocate_bytes((size_t)list->length + 1);
        volatile int64_t next = 0;
        bulk(function, list->data, size, (char *)keep, sizeof(bool), 0, list->length, &next, 1);
        if (timed) {
            loop_record(&timing, profile, list->length);
        }
        return keep;
    }
    bool *keep = calloc((size_t)list->length, sizeof(bool));
    if (keep == NULL) {
        out_of_memory();
    }
    Batch batch = {function,     (void *)adapter, list->data,    size,
                   (char *)keep, sizeof(bool),    list->length,  0,
                   NULL,         list->element,   bulk};
    run_batch(&batch, profile);
    raise_first_panic(&batch);
    return keep;
}

// How many elements pass a named test, whose calls the compiler gave as one
// loop: `count`, and `filter(...).length()`.
int64_t destrier_list_count_bulk(List *list, Closure *function, Adapter1 adapter,
                                 BlockProfile *profile, Bulk bulk) {
    bool *keep = list_passing(list, function, adapter, profile, bulk);
    int64_t count = 0;
    for (int64_t index = 0; index < list->length; index++) {
        count += keep[index];
    }
    free(keep);
    return count;
}

static List *list_filter(List *list, Closure *function, Adapter1 adapter, BlockProfile *profile,
                         Bulk bulk) {
    if (bulk != NULL) {
        bool *keep = list_passing(list, function, adapter, profile, bulk);
        List *kept = list_kept(list, keep);
        free(keep);
        return kept;
    }
    if (profile == NULL || list->length < 2 || runs_alone()) {
        return list_filter_in_order(list, function, adapter);
    }
    if (!batch_wanted(profile, list->length)) {
        LoopTiming timing;
        bool timed = loop_timed(&timing);
        List *kept = list_filter_in_order(list, function, adapter);
        if (timed) {
            loop_record(&timing, profile, list->length);
        }
        return kept;
    }
    const TypeInfo *element = list->element;
    bool *keep = calloc((size_t)list->length, sizeof(bool));
    if (keep == NULL) {
        out_of_memory();
    }
    Batch batch = {function,     (void *)adapter, list->data,   element->size,
                   (char *)keep, sizeof(bool),    list->length, 0,
                   NULL,         element,         NULL};
    run_batch(&batch, profile);
    raise_first_panic(&batch);
    List *kept = list_kept(list, keep);
    free(keep);
    return kept;
}

// `map` over a named function on a list the caller gives up (a temporary,
// or a binding read for the last time). When nothing else holds the list
// and the results take as much room as the elements, each result goes in
// the slot of its element, which the call takes: no second list.
List *destrier_list_map_owned_bulk(List *list, Closure *function, Adapter1 adapter,
                                   const TypeInfo *result, BlockProfile *profile, Bulk bulk) {
    if (!list_alone(list, 1) || list->element->size != result->size) {
        List *mapped = list_map(list, function, adapter, result, profile, bulk);
        destrier_release(list);
        return mapped;
    }
    // From here the slots hold the results, as each call is made.
    list->element = result;
    int64_t size = result->size;
    if (profile == NULL || list->length < 2 || runs_alone() ||
        !batch_wanted(profile, list->length)) {
        LoopTiming timing;
        bool timed = profile != NULL && list->length >= 2 && !runs_alone() && loop_timed(&timing);
        volatile int64_t next = 0;
        bulk(function, list->data, size, list->data, size, 0, list->length, &next, 0);
        if (timed) {
            loop_record(&timing, profile, list->length);
        }
        return list;
    }
    Batch batch = {function, (void *)adapter, list->data, size, list->data, size, list->length,
                   0,        NULL,            NULL,       bulk};
    run_batch(&batch, profile);
    raise_first_panic(&batch);
    return list;
}

// `filter` over a named function on a list the caller gives up: when
// nothing else holds it, the kept elements move to its front.
List *destrier_list_filter_owned_bulk(List *list, Closure *function, Adapter1 adapter,
                                      BlockProfile *profile, Bulk bulk) {
    if (!list_alone(list, 1) || list->length < 2) {
        List *kept = list_filter(list, function, adapter, profile, bulk);
        destrier_release(list);
        return kept;
    }
    const TypeInfo *element = list->element;
    int64_t size = element->size;
    bool *keep = allocate_bytes((size_t)list->length + 1);
    if (profile == NULL || runs_alone() || !batch_wanted(profile, list->length)) {
        LoopTiming timing;
        bool timed = profile != NULL && !runs_alone() && loop_timed(&timing);
        volatile int64_t next = 0;
        bulk(function, list->data, size, (char *)keep, sizeof(bool), 0, list->length, &next, 1);
        if (timed) {
            loop_record(&timing, profile, list->length);
        }
    } else {
        memset(keep, 0, (size_t)list->length);
        Batch batch = {function,     (void *)adapter, list->data,   size,
                       (char *)keep, sizeof(bool),    list->length, 0,
                       NULL,         element,         bulk};
        run_batch(&batch, profile);
        raise_first_panic(&batch);
    }
    int64_t length = 0;
    if (size == 8) {
        uint64_t *words = (uint64_t *)list->data;
        if (element->release != NULL) {
            for (int64_t index = 0; index < list->length; index++) {
                if (!keep[index]) {
                    slot_release(element, &words[index]);
                }
            }
        }
        for (int64_t index = 0; index < list->length; index++) {
            words[length] = words[index];
            length += keep[index];
        }
    } else {
        for (int64_t index = 0; index < list->length; index++) {
            char *slot = list->data + index * size;
            if (!keep[index]) {
                slot_release(element, slot);
                continue;
            }
            if (length != index) {
                memcpy(list->data + length * size, slot, (size_t)size);
            }
            length++;
        }
    }
    free(keep);
    list->length = length;
    return list;
}

List *destrier_list_filter(List *list, Closure *function, Adapter1 adapter, BlockProfile *profile) {
    return list_filter(list, function, adapter, profile, NULL);
}

// `filter` over a named function, whose calls the compiler gave as one loop.
List *destrier_list_filter_bulk(List *list, Closure *function, Adapter1 adapter,
                                BlockProfile *profile, Bulk bulk) {
    return list_filter(list, function, adapter, profile, bulk);
}


// ----- Items with effects ----------------------------------------------------
//
// `map` with a function that acts on targets, and a `for` statement whose
// body does, run their items at the same time when the items' targets
// differ (spec item 79). The compiler describes the targets of one item as
// keys: a file or URL that is the item itself (the function's parameter or
// the loop's variable), one written in the source, or one computed in the
// body. Before any item starts, each item's keys are compared with those of
// the items before it: two items that may act on the same file or URL, one
// of them writing, become an edge, so the later one waits. The items then
// run as the nodes of a block, which keeps every edge and raises a panic the
// way a block of statements does: the items before it still finish.

typedef struct ItemKey {
    int32_t web;     // 0: a file, 1: a URL
    int32_t write;   // the item may change it (reads may overlap)
    int32_t source;  // 0: the item itself, 1: `literal`, 2: computed in the body
    const char *literal;
} ItemKey;

// One key of one item, ready to compare.
typedef struct ResolvedKey {
    bool web;
    bool write;
    char *name;  // a normalized path or a URL, or NULL when not known
} ResolvedKey;

typedef struct KeyedRun {
    Closure *function;
    Adapter1 adapter;
    char *arguments;  // moved into the calls
    int64_t argument_size;
    char *results;
    int64_t result_size;
} KeyedRun;

static int32_t keyed_item(void *frame, Block *block, int32_t node) {
    (void)block;
    KeyedRun *run = frame;
    run->adapter(run->function, run->arguments + node * run->argument_size,
                 run->results + node * run->result_size);
    return 0;
}

static bool keys_conflict(const ResolvedKey *first, const ResolvedKey *second) {
    if (first->web != second->web || !(first->write || second->write)) {
        return false;
    }
    if (first->name == NULL || second->name == NULL) {
        return true;
    }
    if (first->web) {
        return strcmp(first->name, second->name) == 0;
    }
    // A folder and a file in it count as the same target.
    return strcmp(first->name, second->name) == 0 || path_inside(first->name, second->name) ||
           path_inside(second->name, first->name);
}

// Runs the items of `list` as the nodes of a block, each edge making its later
// item wait for its earlier one. Frees `edges`.
static List *keyed_run(List *list, Closure *function, Adapter1 adapter, const TypeInfo *result,
                       int32_t (*edges)[2], int64_t edge_count, BlockProfile *profile) {
    int64_t count = list->length;
    NodeInfo *nodes = allocate_bytes((size_t)count * sizeof(NodeInfo));
    Successor *successors = allocate_bytes((size_t)edge_count * sizeof(Successor) + 1);
    for (int64_t node = 0; node < count; node++) {
        nodes[node] = (NodeInfo){keyed_item, 0, 0, NULL};
    }
    for (int64_t edge = 0; edge < edge_count; edge++) {
        nodes[edges[edge][0]].successor_count++;
        nodes[edges[edge][1]].predecessors++;
    }
    int64_t next = 0;
    for (int64_t node = 0; node < count; node++) {
        nodes[node].successors = successors + next;
        next += nodes[node].successor_count;
        nodes[node].successor_count = 0;
    }
    for (int64_t edge = 0; edge < edge_count; edge++) {
        NodeInfo *earlier = &nodes[edges[edge][0]];
        ((Successor *)earlier->successors)[earlier->successor_count++] =
            (Successor){edges[edge][1], (int32_t)edge};
    }
    free(edges);

    List *mapped = destrier_list_new(result, count);
    memset(mapped->data, 0, (size_t)(count * result->size));
    KeyedRun run = {function, adapter, retained_copies(list), list->element->size,
                    mapped->data, result->size};
    BlockInfo info = {(int32_t)count, (int32_t)edge_count, nodes, profile, (int32_t)count};
    destrier_run_block(&info, &run);
    free(run.arguments);
    free(nodes);
    free(successors);
    return mapped;
}

List *destrier_list_map_keyed(List *list, Closure *function, Adapter1 adapter,
                            const TypeInfo *result, const ItemKey *keys, int32_t key_count,
                            BlockProfile *profile) {
    int64_t count = list->length;
    if (count < 2 || count > INT32_MAX / 2) {
        return list_map_in_order(list, function, adapter, result, NULL);
    }
    // Two keys conflict only when one of them writes. When the compiler found
    // no target an item may write (reads of tables, files or URLs), no two
    // items can conflict: they all run at once, with no pairwise check.
    bool any_write = false;
    for (int32_t index = 0; index < key_count; index++) {
        any_write |= keys[index].write != 0;
    }
    if (!any_write) {
        return keyed_run(list, function, adapter, result, NULL, 0, profile);
    }
    // Each item's keys; an item's own text is its file or URL.
    ResolvedKey *resolved = allocate_bytes((size_t)(count * key_count) * sizeof(ResolvedKey) + 1);
    bool *writes = allocate_bytes((size_t)count);
    for (int64_t item = 0; item < count; item++) {
        writes[item] = false;
        for (int32_t index = 0; index < key_count; index++) {
            const ItemKey *key = &keys[index];
            ResolvedKey *slot = &resolved[item * key_count + index];
            slot->web = key->web != 0;
            slot->write = key->write != 0;
            writes[item] |= slot->write;
            const char *name = NULL;
            if (key->source == 0) {
                name = (*(String **)(list->data + item * list->element->size))->bytes;
            } else if (key->source == 1) {
                name = key->literal;
            }
            slot->name = name == NULL ? NULL : slot->web ? strdup(name) : normalized_path(name);
        }
    }
    // The edges: each item waits for the earlier items it conflicts with.
    int64_t edge_capacity = 16;
    int64_t edge_count = 0;
    int32_t(*edges)[2] = allocate_bytes((size_t)edge_capacity * sizeof(*edges));
    // Too many edges to keep: the items run in order.
    bool too_many = false;
    int64_t compared = 0;
    for (int64_t later = 1; later < count && !too_many; later++) {
        for (int64_t earlier = 0; earlier < later; earlier++) {
            if (!writes[later] && !writes[earlier]) {
                continue;
            }
            compared++;
            bool conflict = false;
            for (int32_t first = 0; first < key_count && !conflict; first++) {
                for (int32_t second = 0; second < key_count && !conflict; second++) {
                    conflict = keys_conflict(&resolved[later * key_count + first],
                                             &resolved[earlier * key_count + second]);
                }
            }
            if (!conflict) {
                continue;
            }
            if (edge_count == (int64_t)1 << 24) {
                too_many = true;
                break;
            }
            if (edge_count == edge_capacity) {
                edge_capacity *= 2;
                edges = realloc(edges, (size_t)edge_capacity * sizeof(*edges));
                if (edges == NULL) {
                    out_of_memory();
                }
            }
            edges[edge_count][0] = (int32_t)earlier;
            edges[edge_count][1] = (int32_t)later;
            edge_count++;
        }
    }
    if (statistics) {
        atomic_fetch_add(&item_pairs, compared);
    }
    for (int64_t index = 0; index < count * key_count; index++) {
        free(resolved[index].name);
    }
    free(resolved);
    free(writes);

    // Each item waiting for the one before it: nothing can overlap.
    bool chain = too_many || edge_count >= count - 1;
    if (chain && !too_many) {
        int64_t found = 0;
        for (int64_t edge = 0; edge < edge_count; edge++) {
            found += edges[edge][1] == edges[edge][0] + 1;
        }
        chain = found == count - 1;
    }
    if (chain) {
        free(edges);
        return list_map_in_order(list, function, adapter, result, NULL);
    }

    return keyed_run(list, function, adapter, result, edges, edge_count, profile);
}
typedef struct BatchIterator {
    Iterator iterator;
    Iterator *source;
    const TypeInfo *source_element;
    const TypeInfo *element;
    Closure *function;
    void *adapter;
    BlockProfile *profile;
    bool filter;
    bool exhausted;
    int64_t window;
    int64_t count;     // values in the current batch
    int64_t position;  // the next one to hand out
    char *items;       // filter: the source's values (owned until handed out)
    char *results;     // map: the results; filter: one bool per value
    char **panics;
} BatchIterator;

// Releases the values of the batch not handed out yet.
static void batch_release_rest(BatchIterator *batch) {
    for (int64_t index = batch->position; index < batch->count; index++) {
        if (batch->panics[index] != NULL) {
            free(batch->panics[index]);
            batch->panics[index] = NULL;
            if (!batch->filter) {
                continue;
            }
        }
        if (batch->filter) {
            if (batch->source_element->release != NULL) {
                batch->source_element->release(batch->items + index * batch->source_element->size);
            }
        } else if (batch->element->release != NULL) {
            batch->element->release(batch->results + index * batch->element->size);
        }
    }
    batch->position = batch->count;
}

static void batch_iterator_drop(Object *object) {
    BatchIterator *batch = (BatchIterator *)object;
    batch_release_rest(batch);
    free(batch->items);
    free(batch->results);
    free(batch->panics);
    destrier_release(batch->source);
    destrier_release(batch->function);
}

// Takes the next values from the source and runs the calls on them.
static bool batch_refill(BatchIterator *batch) {
    if (batch->exhausted) {
        return false;
    }
    int64_t size = batch->source_element->size;
    int64_t window = batch->window;
    batch->items = realloc(batch->items, (size_t)(window * size) + 1);
    if (batch->items == NULL) {
        out_of_memory();
    }
    int64_t count = 0;
    while (count < window && batch->source->next(batch->source, batch->items + count * size)) {
        count++;
    }
    if (count < window) {
        batch->exhausted = true;
    }
    if (batch->window < 1024) {
        batch->window *= 2;
    }
    if (count == 0) {
        return false;
    }
    int64_t result_size = batch->filter ? (int64_t)sizeof(bool) : batch->element->size;
    free(batch->results);
    batch->results = calloc((size_t)(count * result_size) + 1, 1);
    free(batch->panics);
    batch->panics = no_panics(count);
    if (batch->results == NULL) {
        out_of_memory();
    }
    // The predicate of a filter takes copies; the values stay here until
    // handed out.
    Batch job = {batch->function, batch->adapter, batch->items, size, batch->results,
                 result_size, count, 0, batch->panics,
                 batch->filter ? batch->source_element : NULL};
    run_batch(&job, batch->profile);
    batch->count = count;
    batch->position = 0;
    return true;
}

static bool batch_next(Iterator *iterator, void *out) {
    BatchIterator *batch = (BatchIterator *)iterator;
    for (;;) {
        if (batch->position == batch->count && !batch_refill(batch)) {
            return false;
        }
        int64_t index = batch->position++;
        if (batch->panics[index] != NULL) {
            char *message = batch->panics[index];
            batch->panics[index] = NULL;
            raise_panic(message);
        }
        if (!batch->filter) {
            memcpy(out, batch->results + index * batch->element->size,
                   (size_t)batch->element->size);
            return true;
        }
        char *item = batch->items + index * batch->source_element->size;
        if (((bool *)batch->results)[index]) {
            memcpy(out, item, (size_t)batch->source_element->size);
            return true;
        }
        if (batch->source_element->release != NULL) {
            batch->source_element->release(item);
        }
    }
}

static Iterator *batch_start(Generator *generator, bool filter) {
    ensure_pool();
    Mapped *mapped = (Mapped *)generator;
    BatchIterator *batch = destrier_allocate(sizeof(BatchIterator), batch_iterator_drop);
    batch->iterator.next = batch_next;
    batch->source = mapped->source->start(mapped->source);
    batch->source_element = mapped->source->element;
    batch->element = generator->element;
    destrier_retain(mapped->function);
    batch->function = mapped->function;
    batch->adapter = mapped->adapter;
    batch->profile = mapped->profile;
    batch->filter = filter;
    batch->exhausted = false;
    batch->window = thread_count * 2 > 2 ? thread_count * 2 : 2;
    batch->count = 0;
    batch->position = 0;
    batch->items = NULL;
    batch->results = NULL;
    batch->panics = NULL;
    return &batch->iterator;
}

// The script runs on a thread of its own with a large stack: while it waits
// for a block it may run other nodes on top of its own calls, and deep
// recursion should not depend on the size of the process's main stack.
static void (*script_function)(void);

// Running past the end of a thread's stack (deep recursion that is not a tail
// call) is a panic like any other: the handler runs on a small stack of its
// own, keeps what was already printed and stops the program. Nothing else in
// compiled code reads or writes memory it does not own, so any fault here is
// taken to be the stack running out.
#ifdef DESTRIER_WEB
// In a browser, running out of stack traps, which the page reports.
static void prepare_thread_stack(void) {}
static void catch_stack_overflow(void) {}
#elif defined(DESTRIER_WINDOWS)
// Windows raises an exception when a thread's stack runs out, and keeps a
// guard page's room for its handler.
static LONG CALLBACK crashed(EXCEPTION_POINTERS *exception);

// With DESTRIER_EXCEPTIONS set to a folder: the program's own addresses
// found on the stack (return addresses among them), as linked (image base
// 0x140000000), in <folder>/<pid>.txt, and a copy of the program beside it,
// for addr2line.
static void exception_trail(EXCEPTION_POINTERS *exception) {
    const char *folder = getenv("DESTRIER_EXCEPTIONS");
    if (folder == NULL || strlen(folder) < 2) {
        return;
    }
    char *base = (char *)GetModuleHandleA(NULL);
    IMAGE_NT_HEADERS *headers =
        (IMAGE_NT_HEADERS *)(base + ((IMAGE_DOS_HEADER *)base)->e_lfanew);
    uintptr_t low = (uintptr_t)base;
    uintptr_t high = low + headers->OptionalHeader.SizeOfImage;
    uintptr_t linked = 0x140000000u;
    char path[MAX_PATH + 64];
    snprintf(path, sizeof path, "%s\\%lu.txt", folder, (unsigned long)GetCurrentProcessId());
    FILE *trail = fopen(path, "a");
    if (trail == NULL) {
        return;
    }
    CONTEXT *context = exception->ContextRecord;
    fprintf(trail, "exception 0x%08lx\n0x%llx\n",
            (unsigned long)exception->ExceptionRecord->ExceptionCode,
            (unsigned long long)(context->Rip - low + linked));
    uintptr_t *slot = (uintptr_t *)context->Rsp;
    NT_TIB *tib = (NT_TIB *)NtCurrentTeb();
    uintptr_t *top = (uintptr_t *)tib->StackBase;
    for (int count = 0; slot < top && count < 200000; slot++, count++) {
        if (*slot >= low && *slot < high) {
            fprintf(trail, "0x%llx\n", (unsigned long long)(*slot - low + linked));
        }
    }
    fclose(trail);
    char program[MAX_PATH];
    if (GetModuleFileNameA(NULL, program, sizeof program) > 0) {
        snprintf(path, sizeof path, "%s\\%lu.exe", folder, (unsigned long)GetCurrentProcessId());
        CopyFileA(program, path, FALSE);
    }
}

static LONG CALLBACK stack_overflow(EXCEPTION_POINTERS *exception) {
    DWORD code = exception->ExceptionRecord->ExceptionCode;
    if (code != EXCEPTION_STACK_OVERFLOW) {
        // A fault in the program itself ends it here, before Windows walks
        // the stack to find a handler (a walk that can itself fail, with
        // 0xC00000FF, and then nothing says where it was). Faults in other
        // modules are left to them: some catch their own.
        HMODULE module = NULL;
        bool fatal = code == EXCEPTION_ACCESS_VIOLATION ||
                     code == EXCEPTION_ILLEGAL_INSTRUCTION ||
                     code == EXCEPTION_INT_DIVIDE_BY_ZERO ||
                     code == EXCEPTION_PRIV_INSTRUCTION || code == EXCEPTION_IN_PAGE_ERROR;
        if (fatal &&
            GetModuleHandleExA(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS |
                                   GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                               (LPCSTR)exception->ExceptionRecord->ExceptionAddress,
                               &module) &&
            module == GetModuleHandleA(NULL)) {
            crashed(exception);
            TerminateProcess(GetCurrentProcess(), (UINT)code);
        }
        if (getenv("DESTRIER_EXCEPTIONS") != NULL) {
            // Every exception, even one another module handles: where a
            // program stops without a word.
            crashed(exception);
            exception_trail(exception);
        }
        return EXCEPTION_CONTINUE_SEARCH;
    }
    fflush(stdout);
    static const char message[] = "panic: stack overflow\n";
    int written = _write(2, message, sizeof message - 1);
    (void)written;
    _exit(101);
}

// Room kept at the end of each thread's stack for the handler.
static void prepare_thread_stack(void) {
    ULONG room = 64 * 1024;
    SetThreadStackGuarantee(&room);
}

// Any other fault ends the program with its exception code (`dst run`
// reports it); first it says where, by module and offset, as Windows keeps
// no core files to look at.
static LONG CALLBACK crashed(EXCEPTION_POINTERS *exception) {
    void *address = exception->ExceptionRecord->ExceptionAddress;
    HMODULE module = NULL;
    char name[MAX_PATH] = "?";
    if (GetModuleHandleExA(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS |
                               GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                           (LPCSTR)address, &module) &&
        GetModuleFileNameA(module, name, sizeof name) == 0) {
        strcpy(name, "?");
    }
    const char *file = strrchr(name, '\\');
    fflush(stdout);
    fprintf(stderr, "panic: crashed (exception 0x%08lx in %s+0x%llx)\n",
            (unsigned long)exception->ExceptionRecord->ExceptionCode,
            file != NULL ? file + 1 : name,
            (unsigned long long)((char *)address - (char *)module));
    fflush(stderr);
    return EXCEPTION_CONTINUE_SEARCH;
}

static void catch_stack_overflow(void) {
    SetUnhandledExceptionFilter(crashed);
    AddVectoredExceptionHandler(1, stack_overflow);
}
#else
static void stack_overflow(int signal) {
    (void)signal;
    fflush(stdout);
    static const char message[] = "panic: stack overflow\n";
    ssize_t written = write(STDERR_FILENO, message, sizeof message - 1);
    (void)written;
    _exit(101);
}

static void prepare_thread_stack(void) {
    stack_t alternate;
    alternate.ss_size = 64 * 1024;
    alternate.ss_sp = malloc(alternate.ss_size);
    alternate.ss_flags = 0;
    if (alternate.ss_sp != NULL) {
        sigaltstack(&alternate, NULL);
    }
}

static void catch_stack_overflow(void) {
    struct sigaction action;
    memset(&action, 0, sizeof action);
    action.sa_handler = stack_overflow;
    action.sa_flags = SA_ONSTACK;
    sigemptyset(&action.sa_mask);
    sigaction(SIGSEGV, &action, NULL);
    sigaction(SIGBUS, &action, NULL);
}
#endif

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

static Closure *page_handler;
static Adapter1 page_adapter;

#if !defined(DESTRIER_WEB)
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

// ----- The program's arguments and environment ---------------------------------

static int program_argument_count;
static char **program_arguments;

// The arguments given after the program's name, as a list of strings.
List *destrier_arguments(const TypeInfo *info) {
    int64_t count = program_argument_count > 1 ? program_argument_count - 1 : 0;
    List *list = destrier_list_new(info, count);
    String **items = (String **)list->data;
    for (int64_t index = 0; index < count; index++) {
        items[index] = string_from_c(program_arguments[index + 1]);
    }
    return list;
}

// What `system` tells of where the program runs: 0 the folder relative paths
// start from, 1 the program's own file, 2 the system, 3 its processor. Empty
// when the system does not say.
String *destrier_system_fact(int64_t word) {
    switch (destrier_int_clamp(word)) {
#ifndef DESTRIER_WEB
    case 0: {
        char *folder = getcwd(NULL, 0);
        if (folder == NULL) {
            return string_from_c("");
        }
#ifdef DESTRIER_WINDOWS
        for (char *at = folder; *at != '\0'; at++) {
            if (*at == '\\') {
                *at = '/';
            }
        }
#endif
        String *made = string_from_c(folder);
        free(folder);
        return made;
    }
    case 1: {
        char own[4096];
        program_path(own, sizeof own);
        return string_from_c(own);
    }
#endif
    case 2:
#if defined(DESTRIER_WEB)
        return string_from_c("browser");
#elif defined(DESTRIER_WINDOWS)
        return string_from_c("windows");
#elif defined(DESTRIER_IOS)
        return string_from_c("ios");
#elif defined(__APPLE__)
        return string_from_c("macos");
#elif defined(__ANDROID__)
        return string_from_c("android");
#else
        return string_from_c("linux");
#endif
    case 3:
#if defined(__aarch64__) || defined(_M_ARM64)
        return string_from_c("arm64");
#elif defined(__x86_64__) || defined(_M_X64)
        return string_from_c("x86_64");
#elif defined(__wasm__)
        return string_from_c("wasm");
#else
        return string_from_c("");
#endif
    default:
        return string_from_c("");
    }
}

// The value of an environment variable, or NULL when it is not set.
String *destrier_environment(String *name) {
    const char *value = getenv(name->bytes);
    return value == NULL ? NULL : string_from_c(value);
}

// ----- Databases: what `sql.dst` reads of a statement's result ---------------------

// A `sql.Location`, as compiled code lays it out.
typedef struct Location {
    Object header;
    String *driver;
    String *address;
} Location;

static void keep_forever(Object *object) {
    // Negative counts never change (`retain_object`), whatever a count under
    // way on another thread still adds.
    if (atomic_load(&object->count) >= 0) {
        atomic_store(&object->count, INT64_MIN / 2);
        count_live(-1);
    }
}

// Keeps the location a database worked out in `slot` until the program
// ends, and gives the one kept: another thread's, when it came first.
// Every thread's statements read it, so its count stays as it is.
Location *destrier_place_keep(_Atomic(Location *) *slot, Location *location) {
    static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
    pthread_mutex_lock(&lock);
    Location *kept = atomic_load(slot);
    if (kept == NULL) {
        keep_forever(&location->driver->header);
        keep_forever(&location->address->header);
        keep_forever(&location->header);
        atomic_store(slot, location);
        kept = location;
        location = NULL;
    }
    pthread_mutex_unlock(&lock);
    if (location != NULL) {
        destrier_release(location);
    }
    return kept;
}

static const String *sql_cell(const List *cells, int64_t index) {
    int64_t place = is_small(index) ? small_value(index) : -1;
    if (place < 0 || place >= cells->length) {
        return NULL;
    }
    return ((String *const *)cells->data)[place];
}

// The whole number a cell holds (`i12`), when it has at most 18 digits:
// false for any other cell.
bool destrier_sql_int(const List *cells, int64_t index, int64_t *out) {
    const String *cell = sql_cell(cells, index);
    if (cell == NULL || cell->bytes[0] != 'i' || cell->length > 20) {
        return false;
    }
    const char *digit = cell->bytes + 1;
    const char *end = cell->bytes + cell->length;
    bool negative = *digit == '-';
    digit += negative;
    if (digit == end || end - digit > 18) {
        return false;
    }
    int64_t value = 0;
    for (; digit < end; digit++) {
        if (*digit < '0' || *digit > '9') {
            return false;
        }
        value = value * 10 + (*digit - '0');
    }
    *out = small_word(negative ? -value : value);
    return true;
}

// The number a cell holds (`r1.5`, or a whole one): false for any other.
bool destrier_sql_float(const List *cells, int64_t index, double *out) {
    const String *cell = sql_cell(cells, index);
    return cell != NULL && (cell->bytes[0] == 'r' || cell->bytes[0] == 'i') &&
           float_from_text(cell->bytes + 1, (size_t)cell->length - 1, out);
}

// The decimal digits of `value` (not negative) at `out`; gives their number.
static size_t whole_digits(char *out, int64_t value) {
    char reversed[20];
    size_t count = 0;
    do {
        reversed[count++] = (char)('0' + value % 10);
        value /= 10;
    } while (value > 0);
    for (size_t index = 0; index < count; index++) {
        out[index] = reversed[count - 1 - index];
    }
    return count;
}

// `text` with each `?` numbered `$start`, `$start + 1`, ...
String *destrier_sql_numbered(String *text, int64_t start_word) {
    int64_t next = is_small(start_word) ? small_value(start_word) : 1;
    size_t places = 0;
    for (const char *at = text->bytes; (at = strchr(at, '?')) != NULL; at++) {
        places++;
    }
    if (places == 0) {
        destrier_retain(text);
        return text;
    }
    String *numbered =
        destrier_allocate((int64_t)sizeof(String) + text->length + (int64_t)places * 20 + 1, NULL);
    char *out = numbered->bytes;
    const char *from = text->bytes;
    const char *end = text->bytes + text->length;
    for (;;) {
        const char *place = places > 0 ? strchr(from, '?') : NULL;
        size_t length = (size_t)((place != NULL ? place : end) - from);
        memcpy(out, from, length);
        out += length;
        if (place == NULL) {
            break;
        }
        places--;
        *out++ = '$';
        out += whole_digits(out, next++);
        from = place + 1;
    }
    *out = '\0';
    numbered->length = out - numbered->bytes;
    return numbered;
}

// `$first, $first + 1, ...` for `count` values.
String *destrier_sql_places(int64_t first_word, int64_t count_word) {
    int64_t first = is_small(first_word) ? small_value(first_word) : 1;
    int64_t count = is_small(count_word) ? small_value(count_word) : 0;
    if (count <= 0) {
        return destrier_string_new("", 0);
    }
    char *text = allocate_bytes((size_t)count * 23);
    size_t length = 0;
    for (int64_t index = 0; index < count; index++) {
        if (index > 0) {
            text[length++] = ',';
            text[length++] = ' ';
        }
        text[length++] = '$';
        length += whole_digits(text + length, first + index);
    }
    String *places = destrier_string_new(text, (int64_t)length);
    free(text);
    return places;
}

// The text of a cell without its tag; NULL for a null one.
String *destrier_sql_text(const List *cells, int64_t index) {
    const String *cell = sql_cell(cells, index);
    if (cell == NULL || cell->bytes[0] == 'n') {
        return NULL;
    }
    return destrier_string_new(cell->bytes + 1, cell->length - 1);
}

// ----- Running other programs (`system.run`) ---------------------------------------

// A growing buffer of bytes, NUL-terminated.
typedef struct ProcessText {
    char *bytes;
    size_t length;
    size_t capacity;
} ProcessText;

static void process_add(ProcessText *text, const char *bytes, size_t length) {
    if (text->length + length + 1 > text->capacity) {
        size_t capacity = text->capacity == 0 ? 256 : text->capacity;
        while (capacity < text->length + length + 1) {
            capacity *= 2;
        }
        text->bytes = realloc(text->bytes, capacity);
        if (text->bytes == NULL) {
            out_of_memory();
        }
        text->capacity = capacity;
    }
    if (length > 0) {
        memcpy(text->bytes + text->length, bytes, length);
    }
    text->length += length;
    text->bytes[text->length] = '\0';
}

// The length of the well-formed UTF-8 sequence at `at`, or 0.
static size_t process_utf8_sequence(const unsigned char *at, size_t room) {
    size_t length;
    uint32_t code;
    if (at[0] >= 0xC2 && at[0] <= 0xDF) {
        length = 2;
        code = at[0] & 0x1F;
    } else if (at[0] >= 0xE0 && at[0] <= 0xEF) {
        length = 3;
        code = at[0] & 0x0F;
    } else if (at[0] >= 0xF0 && at[0] <= 0xF4) {
        length = 4;
        code = at[0] & 0x07;
    } else {
        return 0;
    }
    if (room < length) {
        return 0;
    }
    for (size_t index = 1; index < length; index++) {
        if ((at[index] & 0xC0) != 0x80) {
            return 0;
        }
        code = (code << 6) | (at[index] & 0x3F);
    }
    if ((length == 3 && (code < 0x800 || (code >= 0xD800 && code <= 0xDFFF))) ||
        (length == 4 && (code < 0x10000 || code > 0x10FFFF))) {
        return 0;
    }
    return length;
}

// Adds a field: its length in characters, `:`, then the text, each byte
// that is not part of well-formed UTF-8 replaced by U+FFFD.
static void process_field(ProcessText *text, const char *bytes, size_t length) {
    const unsigned char *at = (const unsigned char *)bytes;
    ProcessText clean = {0};
    process_add(&clean, "", 0);
    size_t characters = 0;
    size_t index = 0;
    while (index < length) {
        size_t sequence = at[index] < 0x80 ? 1 : process_utf8_sequence(at + index, length - index);
        if (sequence == 0) {
            process_add(&clean, "\xEF\xBF\xBD", 3);
            index++;
        } else {
            process_add(&clean, bytes + index, sequence);
            index += sequence;
        }
        characters++;
    }
    char size[32];
    int written = snprintf(size, sizeof size, "%zu:", characters);
    process_add(text, size, (size_t)written);
    process_add(text, clean.bytes, clean.length);
    free(clean.bytes);
}

static void process_field_c(ProcessText *text, const char *bytes) {
    process_field(text, bytes, strlen(bytes));
}

// The fields of `bytes` (as `process_field` writes them), each copied.
static size_t process_fields(const char *bytes, size_t length, char ***fields) {
    size_t count = 0;
    size_t room = 8;
    *fields = allocate_bytes(room * sizeof(char *));
    const char *at = bytes;
    const char *end = bytes + length;
    while (at < end) {
        char *colon;
        unsigned long long characters = strtoull(at, &colon, 10);
        if (colon >= end || *colon != ':') {
            break;
        }
        const char *start = colon + 1;
        const char *stop = start;
        while (characters > 0 && stop < end) {
            stop++;
            while (stop < end && ((unsigned char)*stop & 0xC0) == 0x80) {
                stop++;
            }
            characters--;
        }
        if (count == room) {
            room *= 2;
            *fields = realloc(*fields, room * sizeof(char *));
            if (*fields == NULL) {
                out_of_memory();
            }
        }
        size_t size = (size_t)(stop - start);
        char *field = allocate_bytes(size + 1);
        memcpy(field, start, size);
        field[size] = '\0';
        (*fields)[count++] = field;
        at = stop;
    }
    return count;
}

#ifndef DESTRIER_WEB
// ----- Programs running alongside this one (`system.start`) ------------------

// A program started by `system.start`. Threads of its own read its output
// and its errors as they come, so that neither pipe fills up while the
// program reads the other; `lines` gives what they read, line by line, and
// `wait` what is left.
typedef struct BgProcess {
    pthread_mutex_t lock;
    pthread_cond_t changed;
    char *program;
    // Standard output (0) and errors (1): what came, how much the lines
    // read took, and whether the pipe ended.
    ProcessText texts[2];
    size_t taken[2];
    bool ended[2];
    pthread_t readers[2];
    bool reading[2];
    // `wait`'s answer, once the program ended (kept for a second `wait`).
    char *answer;
    size_t answer_length;
#ifdef DESTRIER_WINDOWS
    HANDLE process;
    HANDLE input;
    HANDLE pipes[2];
    // The signal `stop` (15) or `kill` (9) stands for once it ended the
    // program, so that `wait` answers as it does on Linux and macOS.
    int stopped_by;
#else
    pid_t child;
    int input;
    int pipes[2];
#endif
} BgProcess;

static pthread_mutex_t bg_lock = PTHREAD_MUTEX_INITIALIZER;
static BgProcess **bg_processes = NULL;
static size_t bg_count = 0;

static BgProcess *bg_find(int64_t number_word) {
    int64_t number = is_small(number_word) ? small_value(number_word) : 0;
    BgProcess *found = NULL;
    pthread_mutex_lock(&bg_lock);
    if (number >= 1 && (size_t)number <= bg_count) {
        found = bg_processes[number - 1];
    }
    pthread_mutex_unlock(&bg_lock);
    return found;
}

static int64_t bg_add(BgProcess *process) {
    pthread_mutex_lock(&bg_lock);
    bg_processes = realloc(bg_processes, (bg_count + 1) * sizeof(BgProcess *));
    if (bg_processes == NULL) {
        out_of_memory();
    }
    bg_processes[bg_count++] = process;
    int64_t number = (int64_t)bg_count;
    pthread_mutex_unlock(&bg_lock);
    return number;
}

static void bg_received(BgProcess *process, int which, const char *bytes, size_t length) {
    pthread_mutex_lock(&process->lock);
    if (length == 0) {
        process->ended[which] = true;
    } else {
        process_add(&process->texts[which], bytes, length);
    }
    pthread_cond_broadcast(&process->changed);
    pthread_mutex_unlock(&process->lock);
}

// Text for Destrier: each byte that is not part of well-formed UTF-8
// becomes U+FFFD, as in `run`'s outputs.
static String *bg_text(const char *bytes, size_t length) {
    const unsigned char *at = (const unsigned char *)bytes;
    ProcessText clean = {0};
    process_add(&clean, "", 0);
    size_t index = 0;
    while (index < length) {
        size_t sequence = at[index] < 0x80 ? 1 : process_utf8_sequence(at + index, length - index);
        if (sequence == 0) {
            process_add(&clean, "\xEF\xBF\xBD", 3);
            index++;
        } else {
            process_add(&clean, bytes + index, sequence);
            index += sequence;
        }
    }
    String *text = destrier_string_new(clean.bytes, (int64_t)clean.length);
    free(clean.bytes);
    return text;
}

typedef struct BgLines {
    Generator generator;
    BgProcess *process;
    int which;
} BgLines;

typedef struct BgLinesIterator {
    Iterator iterator;
    BgProcess *process;
    int which;
} BgLinesIterator;

static bool bg_lines_next(Iterator *iterator, void *out) {
    BgLinesIterator *lines = (BgLinesIterator *)iterator;
    BgProcess *process = lines->process;
    int which = lines->which;
    if (process == NULL) {
        return false;
    }
    fflush(stdout);
    pthread_mutex_lock(&process->lock);
    for (;;) {
        ProcessText *text = &process->texts[which];
        size_t taken = process->taken[which];
        const char *start = text->bytes == NULL ? NULL : text->bytes + taken;
        const char *end = start == NULL ? NULL : memchr(start, '\n', text->length - taken);
        if (end != NULL || (process->ended[which] && taken < text->length)) {
            size_t length = end != NULL ? (size_t)(end - start) : text->length - taken;
            size_t kept = length;
            if (kept > 0 && start[kept - 1] == '\r') {
                kept--;
            }
            String *line = bg_text(start, kept);
            process->taken[which] = taken + length + (end != NULL ? 1 : 0);
            // What the lines took is let go once it is half the text.
            if (process->taken[which] * 2 > text->length) {
                memmove(text->bytes, text->bytes + process->taken[which],
                        text->length - process->taken[which] + 1);
                text->length -= process->taken[which];
                process->taken[which] = 0;
            }
            pthread_mutex_unlock(&process->lock);
            memcpy(out, &line, sizeof line);
            return true;
        }
        if (process->ended[which]) {
            pthread_mutex_unlock(&process->lock);
            return false;
        }
        pthread_cond_wait(&process->changed, &process->lock);
    }
}

static Iterator *bg_lines_start(Generator *generator) {
    BgLines *lines = (BgLines *)generator;
    BgLinesIterator *iterator = destrier_allocate(sizeof(BgLinesIterator), NULL);
    iterator->iterator.next = bg_lines_next;
    iterator->process = lines->process;
    iterator->which = lines->which;
    return &iterator->iterator;
}

// The lines of a started program's output (`which` 0) or errors (1), as
// they come.
Generator *destrier_process_lines(int64_t number_word, int64_t which_word,
                                  const TypeInfo *info) {
    BgLines *lines = destrier_allocate(sizeof(BgLines), NULL);
    lines->generator.start = bg_lines_start;
    lines->generator.element = info;
    lines->generator.pure = false;
    lines->process = bg_find(number_word);
    lines->which = is_small(which_word) && small_value(which_word) == 1 ? 1 : 0;
    return &lines->generator;
}

// `wait`'s answer from the program's end: as `process_job_answer` writes
// it, with what the lines did not read.
static void bg_answer(BgProcess *process, const char *status, int code,
                      const char *message) {
    ProcessText answer = {0};
    process_add(&answer, "", 0);
    char number[32];
    snprintf(number, sizeof number, "%d", code);
    process_field_c(&answer, status);
    process_field_c(&answer, number);
    for (int which = 0; which < 2; which++) {
        ProcessText *text = &process->texts[which];
        process_field(&answer, text->bytes == NULL ? "" : text->bytes + process->taken[which],
                      text->length - process->taken[which]);
        free(text->bytes);
        *text = (ProcessText){0};
        process->taken[which] = 0;
    }
    process_field_c(&answer, message);
    process->answer = answer.bytes;
    process->answer_length = answer.length;
}

static BgProcess *bg_new(const char *program) {
    BgProcess *process = calloc(1, sizeof *process);
    if (process == NULL) {
        out_of_memory();
    }
    pthread_mutex_init(&process->lock, NULL);
    pthread_cond_init(&process->changed, NULL);
    process->program = copy_text(program);
    return process;
}

#endif

#ifdef DESTRIER_WEB
// A page cannot run programs: no answers, which `system.dst` reads as
// failures to start.
String *destrier_process_run(String *request) {
    (void)request;
    return destrier_string_new("", 0);
}

// A page cannot run programs.
String *destrier_process_start(String *request) {
    (void)request;
    return destrier_string_new("", 0);
}

String *destrier_process_control(int64_t number_word, String *operation, String *text) {
    (void)number_word, (void)operation, (void)text;
    return string_from_c("programs cannot run here");
}

static bool bg_nothing_next(Iterator *iterator, void *out) {
    (void)iterator, (void)out;
    return false;
}

static Iterator *bg_nothing_start(Generator *generator) {
    (void)generator;
    Iterator *iterator = destrier_allocate(sizeof(Iterator), NULL);
    iterator->next = bg_nothing_next;
    return iterator;
}

Generator *destrier_process_lines(int64_t number_word, int64_t which_word,
                                  const TypeInfo *info) {
    (void)number_word, (void)which_word;
    Generator *lines = destrier_allocate(sizeof(Generator), NULL);
    lines->start = bg_nothing_start;
    lines->element = info;
    lines->pure = false;
    return lines;
}
#elif defined(DESTRIER_WINDOWS)
// On Windows: each program is started with CreateProcess, its input fed
// and its outputs read by threads of their own, so that no pipe fills up
// while another is waited on. The request and answer are those of the
// POSIX version below.
typedef struct WinPipe {
    HANDLE handle;
    ProcessText text;
    const char *feed;
    size_t feed_length;
    pthread_t thread;
    bool started;
} WinPipe;

static int64_t process_now_ms(void) {
    return (int64_t)GetTickCount64();
}

static void *process_win_read(void *argument) {
    WinPipe *pipe_end = argument;
    char buffer[16384];
    DWORD got;
    while (ReadFile(pipe_end->handle, buffer, sizeof buffer, &got, NULL) && got > 0) {
        process_add(&pipe_end->text, buffer, got);
    }
    CloseHandle(pipe_end->handle);
    return NULL;
}

static void *process_win_feed(void *argument) {
    WinPipe *pipe_end = argument;
    size_t fed = 0;
    DWORD put;
    while (fed < pipe_end->feed_length &&
           WriteFile(pipe_end->handle, pipe_end->feed + fed,
                     (DWORD)(pipe_end->feed_length - fed > 65536 ? 65536
                                                                 : pipe_end->feed_length - fed),
                     &put, NULL)) {
        fed += put;
    }
    CloseHandle(pipe_end->handle);
    return NULL;
}

// Adds `argument` to a command line, quoted as Windows programs read it.
static void process_win_quote(ProcessText *line, const char *argument) {
    if (line->length > 0) {
        process_add(line, " ", 1);
    }
    if (argument[0] != '\0' && strpbrk(argument, " \t\n\v\"") == NULL) {
        process_add(line, argument, strlen(argument));
        return;
    }
    process_add(line, "\"", 1);
    for (const char *at = argument;; at++) {
        size_t slashes = 0;
        while (*at == '\\') {
            slashes++;
            at++;
        }
        if (*at == '\0') {
            for (size_t index = 0; index < slashes * 2; index++) {
                process_add(line, "\\", 1);
            }
            break;
        }
        size_t doubled = *at == '"' ? slashes * 2 + 1 : slashes;
        for (size_t index = 0; index < doubled; index++) {
            process_add(line, "\\", 1);
        }
        process_add(line, at, 1);
    }
    process_add(line, "\"", 1);
}

// Where `program` is: itself when it names a folder, else searched in
// `path` (with `.exe` when it has no extension); NULL when not found.
static char *process_win_find(const char *program, const char *path) {
    char found[MAX_PATH * 2];
    const char *extension = strchr(program, '.') == NULL ? ".exe" : NULL;
    if (strpbrk(program, "/\\") != NULL) {
        snprintf(found, sizeof found, "%s%s", program, extension != NULL ? extension : "");
        DWORD kind = GetFileAttributesA(found);
        if (kind == INVALID_FILE_ATTRIBUTES || (kind & FILE_ATTRIBUTE_DIRECTORY) != 0) {
            return NULL;
        }
        return copy_text(found);
    }
    if (SearchPathA(path, program, extension, sizeof found, found, NULL) == 0) {
        return NULL;
    }
    return copy_text(found);
}

String *destrier_process_run(String *request) {
    char **requests;
    size_t job_count = process_fields(request->bytes, (size_t)request->length, &requests);
    ProcessText answer = {0};
    process_add(&answer, "", 0);
    HANDLE *processes = allocate_bytes((job_count + 1) * sizeof(HANDLE));
    WinPipe *pipes = allocate_bytes((job_count * 3 + 1) * sizeof(WinPipe));
    memset(pipes, 0, (job_count * 3 + 1) * sizeof(WinPipe));
    char ***job_fields = allocate_bytes((job_count + 1) * sizeof(char **));
    size_t *field_counts = allocate_bytes((job_count + 1) * sizeof(size_t));
    ProcessText *answers = allocate_bytes((job_count + 1) * sizeof(ProcessText));
    memset(answers, 0, (job_count + 1) * sizeof(ProcessText));
    int64_t *limits = allocate_bytes((job_count + 1) * sizeof(int64_t));
    int64_t started_at = process_now_ms();
    for (size_t index = 0; index < job_count; index++) {
        processes[index] = NULL;
        size_t count = process_fields(requests[index], strlen(requests[index]),
                                      &job_fields[index]);
        field_counts[index] = count;
        char **fields = job_fields[index];
        ProcessText *told = &answers[index];
        process_add(told, "", 0);
        size_t argument_count = count >= 5 ? (size_t)strtoull(fields[4], NULL, 10) : 0;
        if (count < 5 || 5 + argument_count > count ||
            (count - 5 - argument_count) % 2 != 0) {
            process_field_c(told, "start");
            process_field_c(told, "0");
            process_field_c(told, "");
            process_field_c(told, "");
            process_field_c(told, "malformed request");
            continue;
        }
        const char *program = fields[0];
        const char *folder = fields[1];
        limits[index] = fields[3][0] == '\0' ? -1 : strtoll(fields[3], NULL, 10);
        // The environment: this program's, with the variables given set.
        size_t given = (count - 5 - argument_count) / 2;
        ProcessText environment = {0};
        process_add(&environment, "", 0);
        char *path = NULL;
        char *inherited = GetEnvironmentStringsA();
        for (char *entry = inherited; entry != NULL && *entry != '\0';
             entry += strlen(entry) + 1) {
            const char *equals = strchr(entry + 1, '=');
            size_t name_length = equals == NULL ? strlen(entry) : (size_t)(equals - entry);
            bool replaced = false;
            for (size_t pair = 0; pair < given; pair++) {
                const char *name = fields[5 + argument_count + pair];
                if (strlen(name) == name_length && _strnicmp(name, entry, name_length) == 0) {
                    replaced = true;
                }
            }
            if (!replaced) {
                process_add(&environment, entry, strlen(entry) + 1);
                if (name_length == 4 && _strnicmp(entry, "PATH", 4) == 0 && equals != NULL) {
                    free(path);
                    path = copy_text(equals + 1);
                }
            }
        }
        if (inherited != NULL) {
            FreeEnvironmentStringsA(inherited);
        }
        for (size_t pair = 0; pair < given; pair++) {
            const char *name = fields[5 + argument_count + pair];
            const char *value = fields[5 + argument_count + given + pair];
            process_add(&environment, name, strlen(name));
            process_add(&environment, "=", 1);
            process_add(&environment, value, strlen(value) + 1);
            if (_stricmp(name, "PATH") == 0) {
                free(path);
                path = copy_text(value);
            }
        }
        process_add(&environment, "\0", 1);
        char *found = process_win_find(program, path);
        free(path);
        char message[640] = "";
        if (found == NULL) {
            snprintf(message, sizeof message, "%.256s: program not found", program);
        } else if (folder[0] != '\0' &&
                   (GetFileAttributesA(folder) == INVALID_FILE_ATTRIBUTES ||
                    (GetFileAttributesA(folder) & FILE_ATTRIBUTE_DIRECTORY) == 0)) {
            snprintf(message, sizeof message, "cannot run %.256s in %.256s: %s", program, folder,
                     strerror(ENOENT));
        }
        if (message[0] != '\0') {
            free(found);
            free(environment.bytes);
            process_field_c(told, "start");
            process_field_c(told, "0");
            process_field_c(told, "");
            process_field_c(told, "");
            process_field_c(told, message);
            continue;
        }
        ProcessText line = {0};
        process_add(&line, "", 0);
        line.length = 0;
        process_win_quote(&line, program);
        for (size_t argument = 0; argument < argument_count; argument++) {
            process_win_quote(&line, fields[5 + argument]);
        }
        SECURITY_ATTRIBUTES inherit = {sizeof inherit, NULL, TRUE};
        HANDLE ends[3][2];
        for (int end = 0; end < 3; end++) {
            CreatePipe(&ends[end][0], &ends[end][1], &inherit, 0);
        }
        // Only the child's ends are inherited.
        SetHandleInformation(ends[0][1], HANDLE_FLAG_INHERIT, 0);
        SetHandleInformation(ends[1][0], HANDLE_FLAG_INHERIT, 0);
        SetHandleInformation(ends[2][0], HANDLE_FLAG_INHERIT, 0);
        STARTUPINFOA start;
        memset(&start, 0, sizeof start);
        start.cb = sizeof start;
        start.dwFlags = STARTF_USESTDHANDLES;
        start.hStdInput = ends[0][0];
        start.hStdOutput = ends[1][1];
        start.hStdError = ends[2][1];
        PROCESS_INFORMATION made;
        fflush(stdout);
        fflush(stderr);
        BOOL ran = CreateProcessA(found, line.bytes, NULL, NULL, TRUE, CREATE_NO_WINDOW,
                                  environment.bytes, folder[0] != '\0' ? folder : NULL, &start,
                                  &made);
        free(line.bytes);
        free(environment.bytes);
        free(found);
        CloseHandle(ends[0][0]);
        CloseHandle(ends[1][1]);
        CloseHandle(ends[2][1]);
        WinPipe *own = &pipes[index * 3];
        own[0].handle = ends[0][1];
        own[1].handle = ends[1][0];
        own[2].handle = ends[2][0];
        if (!ran) {
            for (int end = 0; end < 3; end++) {
                CloseHandle(own[end].handle);
            }
            snprintf(message, sizeof message, "cannot run %.256s: error %lu", program,
                     (unsigned long)GetLastError());
            process_field_c(told, "start");
            process_field_c(told, "0");
            process_field_c(told, "");
            process_field_c(told, "");
            process_field_c(told, message);
            continue;
        }
        CloseHandle(made.hThread);
        processes[index] = made.hProcess;
        own[0].feed = fields[2];
        own[0].feed_length = strlen(fields[2]);
        own[0].started = pthread_create(&own[0].thread, NULL, process_win_feed, &own[0]) == 0;
        own[1].started = pthread_create(&own[1].thread, NULL, process_win_read, &own[1]) == 0;
        own[2].started = pthread_create(&own[2].thread, NULL, process_win_read, &own[2]) == 0;
    }
    for (size_t index = 0; index < job_count; index++) {
        if (processes[index] == NULL) {
            continue;
        }
        char **fields = job_fields[index];
        const char *program = fields[0];
        bool timed_out = false;
        DWORD wait = INFINITE;
        if (limits[index] >= 0) {
            int64_t left = started_at + limits[index] - process_now_ms();
            wait = left > 0 ? (DWORD)left : 0;
        }
        if (WaitForSingleObject(processes[index], wait) == WAIT_TIMEOUT) {
            timed_out = true;
            TerminateProcess(processes[index], 1);
            WaitForSingleObject(processes[index], INFINITE);
        }
        WinPipe *own = &pipes[index * 3];
        for (int end = 0; end < 3; end++) {
            if (own[end].started) {
                pthread_join(own[end].thread, NULL);
            }
        }
        DWORD code = 0;
        GetExitCodeProcess(processes[index], &code);
        CloseHandle(processes[index]);
        ProcessText *told = &answers[index];
        char message[320] = "";
        char number[32];
        const char *status;
        if (timed_out) {
            snprintf(message, sizeof message, "%.256s took longer than %" PRId64 " ms", program,
                     limits[index]);
            status = "timeout";
            code = 0;
        } else {
            status = code == 0 ? "ok" : "exited";
            if (code != 0) {
                snprintf(message, sizeof message, "%.256s exited with code %d", program,
                         (int)code);
            }
        }
        snprintf(number, sizeof number, "%d", (int)code);
        process_field_c(told, status);
        process_field_c(told, number);
        process_field(told, own[1].text.bytes == NULL ? "" : own[1].text.bytes,
                      own[1].text.length);
        process_field(told, own[2].text.bytes == NULL ? "" : own[2].text.bytes,
                      own[2].text.length);
        process_field_c(told, message);
        free(own[1].text.bytes);
        free(own[2].text.bytes);
    }
    for (size_t index = 0; index < job_count; index++) {
        process_field(&answer, answers[index].bytes, answers[index].length);
        free(answers[index].bytes);
        for (size_t field = 0; field < field_counts[index]; field++) {
            free(job_fields[index][field]);
        }
        free(job_fields[index]);
        free(requests[index]);
    }
    free(requests);
    free(processes);
    free(pipes);
    free(job_fields);
    free(field_counts);
    free(answers);
    free(limits);
    String *string = destrier_string_new(answer.bytes, (int64_t)answer.length);
    free(answer.bytes);
    return string;
}

typedef struct BgReader {
    BgProcess *process;
    int which;
} BgReader;

static void *bg_read(void *argument) {
    BgReader *reader = argument;
    BgProcess *process = reader->process;
    int which = reader->which;
    free(reader);
    char buffer[16384];
    DWORD got;
    while (ReadFile(process->pipes[which], buffer, sizeof buffer, &got, NULL) && got > 0) {
        bg_received(process, which, buffer, got);
    }
    bg_received(process, which, NULL, 0);
    return NULL;
}

static String *bg_start_failed(const char *message) {
    ProcessText answer = {0};
    process_add(&answer, "", 0);
    process_field_c(&answer, "start");
    process_field_c(&answer, "0");
    process_field_c(&answer, "");
    process_field_c(&answer, "");
    process_field_c(&answer, message);
    String *result = destrier_string_new(answer.bytes, (int64_t)answer.length);
    free(answer.bytes);
    return result;
}

// As the POSIX version below: starts a program with CreateProcess.
String *destrier_process_start(String *request) {
    char **fields;
    size_t count = process_fields(request->bytes, (size_t)request->length, &fields);
    size_t argument_count = count >= 5 ? (size_t)strtoull(fields[4], NULL, 10) : 0;
    String *result = NULL;
    char message[640] = "";
    if (count < 5 || 5 + argument_count > count || (count - 5 - argument_count) % 2 != 0) {
        result = bg_start_failed("malformed request");
        goto done;
    }
    const char *program = fields[0];
    const char *folder = fields[1];
    size_t given = (count - 5 - argument_count) / 2;
    ProcessText environment = {0};
    process_add(&environment, "", 0);
    char *path = NULL;
    char *inherited = GetEnvironmentStringsA();
    for (char *entry = inherited; entry != NULL && *entry != '\0'; entry += strlen(entry) + 1) {
        const char *equals = strchr(entry + 1, '=');
        size_t name_length = equals == NULL ? strlen(entry) : (size_t)(equals - entry);
        bool replaced = false;
        for (size_t pair = 0; pair < given; pair++) {
            const char *name = fields[5 + argument_count + pair];
            if (strlen(name) == name_length && _strnicmp(name, entry, name_length) == 0) {
                replaced = true;
            }
        }
        if (!replaced) {
            process_add(&environment, entry, strlen(entry) + 1);
            if (name_length == 4 && _strnicmp(entry, "PATH", 4) == 0 && equals != NULL) {
                free(path);
                path = copy_text(equals + 1);
            }
        }
    }
    if (inherited != NULL) {
        FreeEnvironmentStringsA(inherited);
    }
    for (size_t pair = 0; pair < given; pair++) {
        const char *name = fields[5 + argument_count + pair];
        const char *value = fields[5 + argument_count + given + pair];
        process_add(&environment, name, strlen(name));
        process_add(&environment, "=", 1);
        process_add(&environment, value, strlen(value) + 1);
        if (_stricmp(name, "PATH") == 0) {
            free(path);
            path = copy_text(value);
        }
    }
    process_add(&environment, "\0", 1);
    char *found = process_win_find(program, path);
    free(path);
    if (found == NULL) {
        snprintf(message, sizeof message, "%.256s: program not found", program);
    } else if (folder[0] != '\0' &&
               (GetFileAttributesA(folder) == INVALID_FILE_ATTRIBUTES ||
                (GetFileAttributesA(folder) & FILE_ATTRIBUTE_DIRECTORY) == 0)) {
        snprintf(message, sizeof message, "cannot run %.256s in %.256s: %s", program, folder,
                 strerror(ENOENT));
    }
    if (message[0] != '\0') {
        free(found);
        free(environment.bytes);
        result = bg_start_failed(message);
        goto done;
    }
    ProcessText line = {0};
    process_add(&line, "", 0);
    line.length = 0;
    process_win_quote(&line, program);
    for (size_t argument = 0; argument < argument_count; argument++) {
        process_win_quote(&line, fields[5 + argument]);
    }
    SECURITY_ATTRIBUTES inherit = {sizeof inherit, NULL, TRUE};
    HANDLE ends[3][2];
    for (int end = 0; end < 3; end++) {
        CreatePipe(&ends[end][0], &ends[end][1], &inherit, 0);
    }
    SetHandleInformation(ends[0][1], HANDLE_FLAG_INHERIT, 0);
    SetHandleInformation(ends[1][0], HANDLE_FLAG_INHERIT, 0);
    SetHandleInformation(ends[2][0], HANDLE_FLAG_INHERIT, 0);
    STARTUPINFOA start;
    memset(&start, 0, sizeof start);
    start.cb = sizeof start;
    start.dwFlags = STARTF_USESTDHANDLES;
    start.hStdInput = ends[0][0];
    start.hStdOutput = ends[1][1];
    start.hStdError = ends[2][1];
    PROCESS_INFORMATION made;
    fflush(stdout);
    fflush(stderr);
    BOOL ran = CreateProcessA(found, line.bytes, NULL, NULL, TRUE, CREATE_NO_WINDOW,
                              environment.bytes, folder[0] != '\0' ? folder : NULL, &start, &made);
    free(line.bytes);
    free(environment.bytes);
    free(found);
    CloseHandle(ends[0][0]);
    CloseHandle(ends[1][1]);
    CloseHandle(ends[2][1]);
    if (!ran) {
        CloseHandle(ends[0][1]);
        CloseHandle(ends[1][0]);
        CloseHandle(ends[2][0]);
        snprintf(message, sizeof message, "cannot run %.256s: error %lu", program,
                 (unsigned long)GetLastError());
        result = bg_start_failed(message);
        goto done;
    }
    CloseHandle(made.hThread);
    BgProcess *process = bg_new(program);
    process->process = made.hProcess;
    process->input = ends[0][1];
    process->pipes[0] = ends[1][0];
    process->pipes[1] = ends[2][0];
    for (int which = 0; which < 2; which++) {
        BgReader *reader = allocate_bytes(sizeof *reader);
        reader->process = process;
        reader->which = which;
        process->reading[which] =
            pthread_create(&process->readers[which], NULL, bg_read, reader) == 0;
        if (!process->reading[which]) {
            free(reader);
            process->ended[which] = true;
        }
    }
    int64_t number = bg_add(process);
    ProcessText answer = {0};
    process_add(&answer, "", 0);
    char text[32];
    process_field_c(&answer, "running");
    snprintf(text, sizeof text, "%" PRId64, number);
    process_field_c(&answer, text);
    snprintf(text, sizeof text, "%lu", (unsigned long)made.dwProcessId);
    process_field_c(&answer, text);
    result = destrier_string_new(answer.bytes, (int64_t)answer.length);
    free(answer.bytes);
done:
    for (size_t field = 0; field < count; field++) {
        free(fields[field]);
    }
    free(fields);
    return result;
}

String *destrier_process_control(int64_t number_word, String *operation, String *text) {
    BgProcess *process = bg_find(number_word);
    const char *what = operation->bytes;
    if (process == NULL) {
        return string_from_c(strcmp(what, "wait") == 0 ? "" : "no such program");
    }
    if (strcmp(what, "write") == 0) {
        if (process->answer != NULL || process->input == NULL) {
            return string_from_c("its input is closed");
        }
        size_t done = 0;
        while (done < (size_t)text->length) {
            DWORD put;
            DWORD size = (DWORD)((size_t)text->length - done > 65536 ? 65536
                                                                     : (size_t)text->length - done);
            if (!WriteFile(process->input, text->bytes + done, size, &put, NULL)) {
                return string_from_c("it stopped reading its input");
            }
            done += put;
        }
        return string_from_c("");
    }
    if (strcmp(what, "close") == 0) {
        if (process->input != NULL) {
            CloseHandle(process->input);
            process->input = NULL;
        }
        return string_from_c("");
    }
    if (strcmp(what, "stop") == 0 || strcmp(what, "kill") == 0) {
        // Windows has no polite stop for a program without a window: it is
        // ended, and `wait` reports the signal it stands for.
        // Marked under the lock before it ends, for a `wait` in another thread.
        pthread_mutex_lock(&process->lock);
        if (process->answer == NULL && process->stopped_by == 0 &&
            WaitForSingleObject(process->process, 0) == WAIT_TIMEOUT) {
            process->stopped_by = strcmp(what, "stop") == 0 ? 15 : 9;
            if (!TerminateProcess(process->process, 1)) {
                process->stopped_by = 0;
            }
        }
        pthread_mutex_unlock(&process->lock);
        return string_from_c("");
    }
    if (process->answer == NULL) {
        fflush(stdout);
        if (process->input != NULL) {
            CloseHandle(process->input);
            process->input = NULL;
        }
        WaitForSingleObject(process->process, INFINITE);
        for (int which = 0; which < 2; which++) {
            if (process->reading[which]) {
                pthread_join(process->readers[which], NULL);
                process->reading[which] = false;
            }
            CloseHandle(process->pipes[which]);
        }
        DWORD code = 0;
        GetExitCodeProcess(process->process, &code);
        CloseHandle(process->process);
        char message[320] = "";
        pthread_mutex_lock(&process->lock);
        if (process->stopped_by != 0) {
            snprintf(message, sizeof message, "%.256s was stopped by signal %d",
                     process->program, process->stopped_by);
            bg_answer(process, "signal", process->stopped_by, message);
        } else {
            if (code != 0) {
                snprintf(message, sizeof message, "%.256s exited with code %d",
                         process->program, (int)code);
            }
            bg_answer(process, code == 0 ? "ok" : "exited", (int)code, message);
        }
        pthread_mutex_unlock(&process->lock);
    }
    return destrier_string_new(process->answer, (int64_t)process->answer_length);
}

#else
#include <poll.h>
#include <sys/wait.h>
#include <fcntl.h>
extern char **environ;

// Where `program` is, searched in `path` (a PATH value) when its name has
// no slash; NULL when no executable file has that name.
static char *process_find(const char *program, const char *path) {
    if (program[0] == '\0') {
        return NULL;
    }
    if (strchr(program, '/') != NULL) {
        return copy_text(program);
    }
    if (path == NULL) {
        path = "/usr/local/bin:/usr/bin:/bin";
    }
    size_t program_length = strlen(program);
    const char *at = path;
    for (;;) {
        const char *stop = strchr(at, ':');
        size_t length = stop == NULL ? strlen(at) : (size_t)(stop - at);
        char *candidate = allocate_bytes(length + program_length + 3);
        if (length == 0) {
            memcpy(candidate, ".", 1);
            length = 1;
        } else {
            memcpy(candidate, at, length);
        }
        candidate[length] = '/';
        memcpy(candidate + length + 1, program, program_length + 1);
        struct stat info;
        if (stat(candidate, &info) == 0 && S_ISREG(info.st_mode) && access(candidate, X_OK) == 0) {
            return candidate;
        }
        free(candidate);
        if (stop == NULL) {
            return NULL;
        }
        at = stop + 1;
    }
}

static void process_close(int *descriptor) {
    if (*descriptor >= 0) {
        close(*descriptor);
        *descriptor = -1;
    }
}

static int64_t process_now_ms(void) {
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    return (int64_t)now.tv_sec * 1000 + now.tv_nsec / 1000000;
}

// One program of a `process_run` request, from its start to its answer.
typedef struct ProcessJob {
    // Started by `system.start`: its input stays open for `write`.
    bool keep_input;
    char **fields;
    size_t count;
    const char *program;
    pid_t child;
    bool running;
    bool timed_out;
    int input;
    int output_pipe;
    int errors_pipe;
    const char *input_text;
    size_t input_length;
    size_t fed;
    int64_t limit;
    int64_t deadline;
    ProcessText output;
    ProcessText errors;
    // The job's answer as fields, once it has one.
    ProcessText answer;
} ProcessJob;

static void process_job_answer(ProcessJob *job, const char *status, int code,
                               const char *message) {
    ProcessText *answer = &job->answer;
    answer->length = 0;
    process_add(answer, "", 0);
    char number[32];
    snprintf(number, sizeof number, "%d", code);
    process_field_c(answer, status);
    process_field_c(answer, number);
    process_field(answer, job->output.bytes == NULL ? "" : job->output.bytes, job->output.length);
    process_field(answer, job->errors.bytes == NULL ? "" : job->errors.bytes, job->errors.length);
    process_field_c(answer, message);
}

// Starts a job: on success it is running, with its pipes open; otherwise it
// has its answer. The request's fields: the program, the folder to run it
// in ("" for this one), its input, the most milliseconds it may take (""
// for no limit), how many arguments follow, the arguments, then the names
// of environment variables to set, then their values.
static void process_start(ProcessJob *job, const char *request, size_t request_length) {
    job->input = job->output_pipe = job->errors_pipe = -1;
    job->count = process_fields(request, request_length, &job->fields);
    char **fields = job->fields;
    size_t count = job->count;
    size_t argument_count = count >= 5 ? (size_t)strtoull(fields[4], NULL, 10) : 0;
    if (count < 5 || 5 + argument_count > count || (count - 5 - argument_count) % 2 != 0) {
        job->program = "";
        process_job_answer(job, "start", 0, "malformed request");
        return;
    }
    const char *program = fields[0];
    const char *folder = fields[1];
    job->program = program;
    job->input_text = fields[2];
    job->input_length = strlen(fields[2]);
    job->limit = fields[3][0] == '\0' ? -1 : strtoll(fields[3], NULL, 10);

    // The environment: this program's, with the variables given replaced
    // or added.
    size_t inherited = 0;
    while (environ[inherited] != NULL) {
        inherited++;
    }
    size_t given = (count - 5 - argument_count) / 2;
    char **environment = allocate_bytes((inherited + given + 1) * sizeof(char *));
    size_t environment_count = 0;
    const char *path = NULL;
    for (size_t index = 0; index < inherited; index++) {
        const char *entry = environ[index];
        const char *equals = strchr(entry, '=');
        size_t name_length = equals == NULL ? strlen(entry) : (size_t)(equals - entry);
        bool replaced = false;
        for (size_t pair = 0; pair < given; pair++) {
            const char *name = fields[5 + argument_count + pair];
            if (strlen(name) == name_length && strncmp(name, entry, name_length) == 0) {
                replaced = true;
            }
        }
        if (!replaced) {
            environment[environment_count++] = copy_text(entry);
            if (name_length == 4 && strncmp(entry, "PATH", 4) == 0 && equals != NULL) {
                path = equals + 1;
            }
        }
    }
    for (size_t pair = 0; pair < given; pair++) {
        const char *name = fields[5 + argument_count + pair];
        const char *value = fields[5 + argument_count + given + pair];
        size_t length = strlen(name) + strlen(value) + 2;
        char *entry = allocate_bytes(length);
        snprintf(entry, length, "%s=%s", name, value);
        environment[environment_count++] = entry;
        if (strcmp(name, "PATH") == 0) {
            path = entry + 5;
        }
    }
    environment[environment_count] = NULL;

    char **argv = allocate_bytes((argument_count + 2) * sizeof(char *));
    argv[0] = (char *)program;
    for (size_t index = 0; index < argument_count; index++) {
        argv[index + 1] = fields[5 + index];
    }
    argv[argument_count + 1] = NULL;

    char *found = process_find(program, path);
    int to_child[2] = {-1, -1};
    int from_child[2] = {-1, -1};
    int errors_from_child[2] = {-1, -1};
    int report[2] = {-1, -1};
    if (found == NULL) {
        char message[64 + 256];
        snprintf(message, sizeof message, "%.256s: program not found", program);
        process_job_answer(job, "start", 0, message);
        goto free_environment;
    }
    if (pipe(to_child) != 0 || pipe(from_child) != 0 || pipe(errors_from_child) != 0 ||
        pipe(report) != 0) {
        char message[256];
        snprintf(message, sizeof message, "cannot make pipes: %s", strerror(errno));
        process_job_answer(job, "start", 0, message);
        goto close_pipes;
    }
    // Every end closes on `exec`: the child's are copied to 0, 1 and 2
    // first, and the report pipe closing is how the parent tells that
    // `exec` worked.
    int ends[] = {to_child[0], to_child[1], from_child[0], from_child[1],
                  errors_from_child[0], errors_from_child[1], report[0], report[1]};
    for (size_t index = 0; index < sizeof ends / sizeof ends[0]; index++) {
        fcntl(ends[index], F_SETFD, FD_CLOEXEC);
    }
    fflush(stdout);
    fflush(stderr);
    pid_t child = fork();
    if (child < 0) {
        char message[256];
        snprintf(message, sizeof message, "cannot start a process: %s", strerror(errno));
        process_job_answer(job, "start", 0, message);
        goto close_pipes;
    }
    if (child == 0) {
        // Only async-signal-safe calls until `execve`.
        sigset_t none;
        sigemptyset(&none);
        sigprocmask(SIG_SETMASK, &none, NULL);
        signal(SIGPIPE, SIG_DFL);
        dup2(to_child[0], 0);
        dup2(from_child[1], 1);
        dup2(errors_from_child[1], 2);
        int failure = 0;
        if (folder[0] != '\0' && chdir(folder) != 0) {
            failure = errno;
            (void)!write(report[1], "d", 1);
        } else {
            execve(found, argv, environment);
            failure = errno;
            (void)!write(report[1], "e", 1);
        }
        (void)!write(report[1], &failure, sizeof failure);
        _exit(127);
    }
    process_close(&report[1]);
    char what = 0;
    int failure = 0;
    ssize_t reported;
    while ((reported = read(report[0], &what, 1)) < 0 && errno == EINTR) {
    }
    if (reported == 1) {
        while (read(report[0], &failure, sizeof failure) < 0 && errno == EINTR) {
        }
        int ignored;
        while (waitpid(child, &ignored, 0) < 0 && errno == EINTR) {
        }
        char message[600];
        if (what == 'd') {
            snprintf(message, sizeof message, "cannot run %.256s in %.256s: %s", program, folder,
                     strerror(failure));
        } else {
            snprintf(message, sizeof message, "cannot run %.256s: %s", program,
                     strerror(failure));
        }
        process_job_answer(job, "start", 0, message);
        goto close_pipes;
    }
    job->child = child;
    job->running = true;
    job->input = to_child[1];
    job->output_pipe = from_child[0];
    job->errors_pipe = errors_from_child[0];
    to_child[1] = from_child[0] = errors_from_child[0] = -1;
#ifdef F_SETNOSIGPIPE
    fcntl(job->input, F_SETNOSIGPIPE, 1);
#endif
    fcntl(job->input, F_SETFL, fcntl(job->input, F_GETFL) | O_NONBLOCK);
    if (job->input_length == 0 && !job->keep_input) {
        process_close(&job->input);
    }
    job->deadline = job->limit < 0 ? -1 : process_now_ms() + job->limit;
close_pipes:
    for (int index = 0; index < 2; index++) {
        process_close(&to_child[index]);
        process_close(&from_child[index]);
        process_close(&errors_from_child[index]);
        process_close(&report[index]);
    }
    free(found);
free_environment:
    free(argv);
    for (size_t index = 0; index < environment_count; index++) {
        free(environment[index]);
    }
    free(environment);
}

// Reads what is ready on one of a job's pipes, closing it at its end.
static void process_read(int *pipe_end, ProcessText *into) {
    char buffer[16384];
    ssize_t got = read(*pipe_end, buffer, sizeof buffer);
    if (got > 0) {
        process_add(into, buffer, (size_t)got);
    } else if (got == 0 || errno != EINTR) {
        process_close(pipe_end);
    }
}

// Runs programs together and waits for all of them. The request has one
// field per program, each a request as `process_start` takes it; the
// answer has one field per program, in the same order, each the fields
// `process_job_answer` writes.
String *destrier_process_run(String *request) {
    char **requests;
    size_t job_count = process_fields(request->bytes, (size_t)request->length, &requests);
    ProcessJob *jobs = allocate_bytes((job_count == 0 ? 1 : job_count) * sizeof(ProcessJob));
    memset(jobs, 0, (job_count == 0 ? 1 : job_count) * sizeof(ProcessJob));
    for (size_t index = 0; index < job_count; index++) {
        process_start(&jobs[index], requests[index], strlen(requests[index]));
    }

    // Feed the inputs and read every output at once, so that no pipe fills
    // up while another is waited on.
    sigset_t pipe_signal, previous;
    sigemptyset(&pipe_signal);
    sigaddset(&pipe_signal, SIGPIPE);
    pthread_sigmask(SIG_BLOCK, &pipe_signal, &previous);
    struct pollfd *watched = allocate_bytes((job_count * 3 + 1) * sizeof(struct pollfd));
    int **owners = allocate_bytes((job_count * 3 + 1) * sizeof(int *));
    for (;;) {
        nfds_t watched_count = 0;
        int64_t now = process_now_ms();
        int64_t wait = -1;
        for (size_t index = 0; index < job_count; index++) {
            ProcessJob *job = &jobs[index];
            if (!job->running || (job->output_pipe < 0 && job->errors_pipe < 0)) {
                continue;
            }
            if (job->deadline >= 0) {
                if (now >= job->deadline) {
                    // Its pipes are closed at once: a program it started
                    // may still hold them open.
                    job->timed_out = true;
                    kill(job->child, SIGKILL);
                    process_close(&job->input);
                    process_close(&job->output_pipe);
                    process_close(&job->errors_pipe);
                    continue;
                }
                int64_t left = job->deadline - now;
                if (wait < 0 || left < wait) {
                    wait = left;
                }
            }
            int *ends[] = {&job->output_pipe, &job->errors_pipe, &job->input};
            short events[] = {POLLIN, POLLIN, POLLOUT};
            for (int end = 0; end < 3; end++) {
                if (*ends[end] >= 0) {
                    owners[watched_count] = ends[end];
                    watched[watched_count++] = (struct pollfd){*ends[end], events[end], 0};
                }
            }
        }
        if (watched_count == 0) {
            break;
        }
        int ready = poll(watched, watched_count, wait > 1000000 ? 1000000 : (int)wait);
        if (ready < 0 && errno != EINTR) {
            break;
        }
        for (nfds_t slot = 0; ready > 0 && slot < watched_count; slot++) {
            if (watched[slot].revents == 0) {
                continue;
            }
            for (size_t index = 0; index < job_count; index++) {
                ProcessJob *job = &jobs[index];
                if (owners[slot] == &job->output_pipe) {
                    process_read(&job->output_pipe, &job->output);
                } else if (owners[slot] == &job->errors_pipe) {
                    process_read(&job->errors_pipe, &job->errors);
                } else if (owners[slot] == &job->input) {
                    ssize_t put = write(job->input, job->input_text + job->fed,
                                        job->input_length - job->fed);
                    if (put > 0) {
                        job->fed += (size_t)put;
                    }
                    // Done, or the program stopped reading: either way, no
                    // more.
                    if (job->fed == job->input_length ||
                        (put < 0 && errno != EAGAIN && errno != EINTR)) {
                        process_close(&job->input);
                    }
                }
            }
        }
    }
    free(watched);
    free(owners);
#ifndef F_SETNOSIGPIPE
    // Take back a SIGPIPE the writes above raised, before unblocking it.
    sigset_t pending;
    sigpending(&pending);
    if (sigismember(&pending, SIGPIPE)) {
        int taken;
        sigwait(&pipe_signal, &taken);
    }
#endif
    pthread_sigmask(SIG_SETMASK, &previous, NULL);

    ProcessText answer = {0};
    process_add(&answer, "", 0);
    for (size_t index = 0; index < job_count; index++) {
        ProcessJob *job = &jobs[index];
        if (job->running) {
            process_close(&job->input);
            int status = 0;
            while (waitpid(job->child, &status, 0) < 0 && errno == EINTR) {
            }
            char message[320];
            if (job->timed_out) {
                snprintf(message, sizeof message, "%.256s took longer than %" PRId64 " ms",
                         job->program, job->limit);
                process_job_answer(job, "timeout", 0, message);
            } else if (WIFEXITED(status)) {
                int code = WEXITSTATUS(status);
                snprintf(message, sizeof message, "%.256s exited with code %d", job->program,
                         code);
                process_job_answer(job, code == 0 ? "ok" : "exited", code,
                                   code == 0 ? "" : message);
            } else {
                int signal_number = WIFSIGNALED(status) ? WTERMSIG(status) : 0;
                snprintf(message, sizeof message, "%.256s was stopped by signal %d",
                         job->program, signal_number);
                process_job_answer(job, "signal", signal_number, message);
            }
        }
        process_field(&answer, job->answer.bytes, job->answer.length);
        free(job->answer.bytes);
        free(job->output.bytes);
        free(job->errors.bytes);
        for (size_t field = 0; field < job->count; field++) {
            free(job->fields[field]);
        }
        free(job->fields);
        free(requests[index]);
    }
    free(requests);
    free(jobs);
    String *string = destrier_string_new(answer.bytes, (int64_t)answer.length);
    free(answer.bytes);
    return string;
}

static void *bg_read(void *argument);

typedef struct BgReader {
    BgProcess *process;
    int which;
} BgReader;

static void *bg_read(void *argument) {
    BgReader *reader = argument;
    BgProcess *process = reader->process;
    int which = reader->which;
    free(reader);
    char buffer[16384];
    for (;;) {
        ssize_t got = read(process->pipes[which], buffer, sizeof buffer);
        if (got < 0 && errno == EINTR) {
            continue;
        }
        if (got <= 0) {
            break;
        }
        bg_received(process, which, buffer, (size_t)got);
    }
    bg_received(process, which, NULL, 0);
    return NULL;
}

// Starts a program alongside this one: the request is one of `run`'s. The
// answer's fields: "running", its number and its process id; or `run`'s
// answer for a program that could not start.
String *destrier_process_start(String *request) {
    ProcessJob job;
    memset(&job, 0, sizeof job);
    job.keep_input = true;
    process_start(&job, request->bytes, (size_t)request->length);
    String *result;
    if (!job.running) {
        result = destrier_string_new(job.answer.bytes, (int64_t)job.answer.length);
    } else {
        BgProcess *process = bg_new(job.program);
        process->child = job.child;
        process->input = job.input;
        if (process->input >= 0) {
            fcntl(process->input, F_SETFL, fcntl(process->input, F_GETFL) & ~O_NONBLOCK);
        }
        process->pipes[0] = job.output_pipe;
        process->pipes[1] = job.errors_pipe;
        for (int which = 0; which < 2; which++) {
            BgReader *reader = allocate_bytes(sizeof *reader);
            reader->process = process;
            reader->which = which;
            process->reading[which] =
                pthread_create(&process->readers[which], NULL, bg_read, reader) == 0;
            if (!process->reading[which]) {
                free(reader);
                process->ended[which] = true;
            }
        }
        int64_t number = bg_add(process);
        ProcessText answer = {0};
        process_add(&answer, "", 0);
        char text[32];
        process_field_c(&answer, "running");
        snprintf(text, sizeof text, "%" PRId64, number);
        process_field_c(&answer, text);
        snprintf(text, sizeof text, "%ld", (long)job.child);
        process_field_c(&answer, text);
        result = destrier_string_new(answer.bytes, (int64_t)answer.length);
        free(answer.bytes);
    }
    free(job.answer.bytes);
    for (size_t field = 0; field < job.count; field++) {
        free(job.fields[field]);
    }
    free(job.fields);
    return result;
}

// What `system.Process` asks of a started program: "write" `text` to its
// input, "close" its input, "stop" (SIGTERM) or "kill" (SIGKILL) it, or
// "wait" for its end. Gives why it failed ("" when it did not), or for
// "wait" `run`'s answer.
String *destrier_process_control(int64_t number_word, String *operation, String *text) {
    BgProcess *process = bg_find(number_word);
    const char *what = operation->bytes;
    if (process == NULL) {
        return string_from_c(strcmp(what, "wait") == 0 ? "" : "no such program");
    }
    if (strcmp(what, "write") == 0) {
        if (process->answer != NULL || process->input < 0) {
            return string_from_c("its input is closed");
        }
        sigset_t pipe_signal, previous;
        sigemptyset(&pipe_signal);
        sigaddset(&pipe_signal, SIGPIPE);
        pthread_sigmask(SIG_BLOCK, &pipe_signal, &previous);
        size_t done = 0;
        int failure = 0;
        while (done < (size_t)text->length) {
            ssize_t put = write(process->input, text->bytes + done, (size_t)text->length - done);
            if (put < 0) {
                if (errno == EINTR) {
                    continue;
                }
                failure = errno;
                break;
            }
            done += (size_t)put;
        }
        sigset_t pending;
        sigpending(&pending);
        if (sigismember(&pending, SIGPIPE)) {
            int taken;
            sigwait(&pipe_signal, &taken);
        }
        pthread_sigmask(SIG_SETMASK, &previous, NULL);
        if (failure != 0) {
            return string_from_c(failure == EPIPE ? "it stopped reading its input"
                                                  : strerror(failure));
        }
        return string_from_c("");
    }
    if (strcmp(what, "close") == 0) {
        process_close(&process->input);
        return string_from_c("");
    }
    if (strcmp(what, "stop") == 0 || strcmp(what, "kill") == 0) {
        if (process->answer == NULL) {
            kill(process->child, strcmp(what, "stop") == 0 ? SIGTERM : SIGKILL);
        }
        return string_from_c("");
    }
    // "wait"
    if (process->answer == NULL) {
        fflush(stdout);
        process_close(&process->input);
        int status = 0;
        while (waitpid(process->child, &status, 0) < 0 && errno == EINTR) {
        }
        // A program it started may still hold the pipes: their ends are
        // read until then, which `run` does not wait for either.
        for (int which = 0; which < 2; which++) {
            if (process->reading[which]) {
                pthread_join(process->readers[which], NULL);
                process->reading[which] = false;
            }
            process_close(&process->pipes[which]);
        }
        char message[320] = "";
        pthread_mutex_lock(&process->lock);
        if (WIFEXITED(status)) {
            int code = WEXITSTATUS(status);
            if (code != 0) {
                snprintf(message, sizeof message, "%.256s exited with code %d",
                         process->program, code);
            }
            bg_answer(process, code == 0 ? "ok" : "exited", code, message);
        } else {
            int signal_number = WIFSIGNALED(status) ? WTERMSIG(status) : 0;
            snprintf(message, sizeof message, "%.256s was stopped by signal %d",
                     process->program, signal_number);
            bg_answer(process, "signal", signal_number, message);
        }
        pthread_mutex_unlock(&process->lock);
    }
    return destrier_string_new(process->answer, (int64_t)process->answer_length);
}
#endif

#ifdef DESTRIER_WEB
// The one part of `security` a page has: `uuid.Uuid`'s random and
// time-ordered UUIDs, from the browser's random bytes (WASI `random_get`,
// crypto.getRandomValues), answered as runtime/security.c answers them.
String *destrier_security_run(String *operation, String *arguments) {
    if (strcmp(operation->bytes, "uuid") != 0) {
        return string_from_c("5:error36:not available in the browser: security");
    }
    unsigned char bytes[16];
    if (getentropy(bytes, sizeof bytes) != 0) {
        return string_from_c("5:error15:no random bytes");
    }
    bool time_ordered = arguments->length == 3 && arguments->bytes[2] == '7';
    if (time_ordered) {
        struct timespec now;
        clock_gettime(CLOCK_REALTIME, &now);
        uint64_t milliseconds = (uint64_t)now.tv_sec * 1000 + (uint64_t)now.tv_nsec / 1000000;
        for (int index = 0; index < 6; index++) {
            bytes[index] = (unsigned char)(milliseconds >> (40 - 8 * index));
        }
    }
    bytes[6] = (unsigned char)((bytes[6] & 0x0F) | (time_ordered ? 0x70 : 0x40));
    bytes[8] = (unsigned char)((bytes[8] & 0x3F) | 0x80);
    static const char digits[] = "0123456789abcdef";
    char answer[8 + 36 + 1] = "2:ok36:";
    int to = 7;
    for (int from = 0; from < 16; from++) {
        if (from == 4 || from == 6 || from == 8 || from == 10) {
            answer[to++] = '-';
        }
        answer[to++] = digits[bytes[from] >> 4];
        answer[to++] = digits[bytes[from] & 15];
    }
    answer[to] = '\0';
    return string_from_c(answer);
}
#endif

// A program with an admin: the script adding an account, run instead of the
// program for `./app admin user add <name>`.
static void (*admin_script)(void);

void destrier_admin_command(void (*script)(void)) {
    admin_script = script;
}

#if !defined(DESTRIER_WEB)
// One line of standard input, without its newline; not shown when it comes
// from a terminal. NULL at the end of the input.
static char *admin_read_password(const char *prompt, bool terminal) {
    fputs(prompt, stderr);
    fflush(stderr);
    struct termios before;
    bool hidden = terminal && tcgetattr(STDIN_FILENO, &before) == 0;
    if (hidden) {
        struct termios quiet = before;
        quiet.c_lflag &= ~(tcflag_t)ECHO;
        tcsetattr(STDIN_FILENO, TCSANOW, &quiet);
    }
    char *line = NULL;
    size_t size = 0;
    ssize_t length = getline(&line, &size, stdin);
    if (hidden) {
        tcsetattr(STDIN_FILENO, TCSANOW, &before);
    }
    if (terminal) {
        fputc('\n', stderr);
    }
    if (length < 0) {
        free(line);
        return NULL;
    }
    while (length > 0 && (line[length - 1] == '\n' || line[length - 1] == '\r')) {
        line[--length] = '\0';
    }
    return line;
}

// `./app admin user add <name>`: the password from DESTRIER_ADMIN_PASSWORD, or
// asked for (twice on a terminal), then the admin's script. -1 when the
// arguments ask for something else, or the exit code.
static int admin_command(int32_t argument_count, char **arguments) {
    if (admin_script == NULL || argument_count < 2 || strcmp(arguments[1], "admin") != 0) {
        return -1;
    }
    if (argument_count != 5 || strcmp(arguments[2], "user") != 0 || strcmp(arguments[3], "add") != 0) {
        fprintf(stderr, "error: write `%s admin user add <name>`\n", arguments[0]);
        return 2;
    }
    const char *given = getenv("DESTRIER_ADMIN_PASSWORD");
    char *password = given != NULL ? strdup(given) : NULL;
    if (password == NULL) {
        bool terminal = isatty(STDIN_FILENO);
        password = admin_read_password("Password: ", terminal);
        if (password != NULL && terminal) {
            char *again = admin_read_password("Again: ", terminal);
            bool same = again != NULL && strcmp(again, password) == 0;
            free(again);
            if (!same) {
                fprintf(stderr, "error: the passwords differ\n");
                free(password);
                return 1;
            }
        }
        if (password == NULL) {
            fprintf(stderr, "error: no password given\n");
            return 1;
        }
    }
    // Characters, not bytes.
    size_t characters = 0;
    for (const char *at = password; *at != '\0'; at++) {
        characters += ((unsigned char)*at & 0xC0) != 0x80;
    }
    if (characters < 8) {
        fprintf(stderr, "error: a password needs at least 8 characters\n");
        free(password);
        return 1;
    }
    setenv("DESTRIER_ADMIN_NAME", arguments[4], 1);
    setenv("DESTRIER_ADMIN_PASSWORD", password, 1);
    free(password);
    return 0;
}
#endif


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

#ifdef DESTRIER_ANDROID_APP
// ----- An Android app (`dst bundle --target android`) ---------------------------------
//
// The program is the library `libmain.so`, which SDL's Android activity loads
// beside `libSDL3.so` and starts by calling `SDL_main` on a thread of its own.
// What the program prints goes to Android's log (`adb logcat -s destrier`),
// and its files, `save`/`load` included, to the app's own folders.

#include <android/log.h>
#include <dlfcn.h>

// Copies what is written to `fd` (a pipe's read end) into Android's log, a
// line at a time, as `priority`.
typedef struct AndroidLogPipe {
    int fd;
    int priority;
} AndroidLogPipe;

static void *android_log_lines(void *given) {
    AndroidLogPipe pipe_ = *(AndroidLogPipe *)given;
    free(given);
    char line[4096];
    size_t used = 0;
    for (;;) {
        ssize_t got = read(pipe_.fd, line + used, sizeof line - 1 - used);
        if (got <= 0) {
            break;
        }
        used += (size_t)got;
        char *start = line;
        char *end;
        while ((end = memchr(start, '\n', used - (size_t)(start - line))) != NULL) {
            *end = '\0';
            __android_log_write(pipe_.priority, "destrier", start);
            start = end + 1;
        }
        used -= (size_t)(start - line);
        memmove(line, start, used);
        if (used == sizeof line - 1) {
            line[used] = '\0';
            __android_log_write(pipe_.priority, "destrier", line);
            used = 0;
        }
    }
    return NULL;
}

static void android_log_into(int fd, int priority) {
    int ends[2];
    if (pipe(ends) != 0) {
        return;
    }
    dup2(ends[1], fd);
    close(ends[1]);
    AndroidLogPipe *given = malloc(sizeof *given);
    given->fd = ends[0];
    given->priority = priority;
    pthread_t thread;
    if (pthread_create(&thread, NULL, android_log_lines, given) == 0) {
        pthread_detach(thread);
    } else {
        free(given);
    }
}

// The app's folders, from SDL (loaded already by the activity).
static void android_app_folders(void) {
    void *sdl = dlopen("libSDL3.so", RTLD_NOW | RTLD_NOLOAD);
    if (sdl == NULL) {
        sdl = dlopen("libSDL3.so", RTLD_NOW);
    }
    if (sdl == NULL) {
        return;
    }
    const char *(*internal)(void) = (const char *(*)(void))dlsym(sdl,
                                                                 "SDL_GetAndroidInternalStoragePath");
    const char *(*cache)(void) = (const char *(*)(void))dlsym(sdl, "SDL_GetAndroidCachePath");
    const char *files = internal != NULL ? internal() : NULL;
    const char *temporary = cache != NULL ? cache() : NULL;
    if (files != NULL) {
        setenv("HOME", files, 0);
        setenv("DESTRIER_APP_DATA", files, 0);
        if (chdir(files) != 0) {
            fprintf(stderr, "cannot enter the app's folder %s\n", files);
        }
    }
    if (temporary != NULL) {
        setenv("TMPDIR", temporary, 0);
    }
}

__attribute__((visibility("default"))) int SDL_main(int count, char **arguments) {
    setvbuf(stdout, NULL, _IOLBF, 0);
    setvbuf(stderr, NULL, _IOLBF, 0);
    android_log_into(1, ANDROID_LOG_INFO);
    android_log_into(2, ANDROID_LOG_WARN);
    android_app_folders();
    // The program's own `main` (code generation names it so).
    extern int main(int, char **);
    char *name[] = {"app", NULL};
    int code = main(count > 0 ? count : 1, count > 0 ? arguments : name);
    fflush(stdout);
    fflush(stderr);
    return code;
}
#endif

#if defined(DESTRIER_IOS) && !defined(DESTRIER_IOS_APP)
// A program run in the iOS simulator (`xcrun simctl spawn`) starts in the
// simulator's own folder: DESTRIER_IOS_FOLDER names the one it was started
// from (the tests and `dst run` set it).
__attribute__((constructor)) static void ios_start_folder(void) {
    const char *folder = getenv("DESTRIER_IOS_FOLDER");
    if (folder != NULL && folder[0] != '\0' && chdir(folder) != 0) {
        fprintf(stderr, "cannot enter %s\n", folder);
    }
}
#endif

#ifndef DESTRIER_WEB
// ----- Apps that update themselves (`updates`) ----------------------------------------

// Starts the program at `path` again once this one has ended; NULL, or why not.
static const char *update_restart(const char *path) {
#if defined(DESTRIER_WINDOWS)
    char line[4096 + 2];
    snprintf(line, sizeof line, "\"%s\"", path);
    STARTUPINFOA start = {.cb = sizeof start};
    PROCESS_INFORMATION started = {0};
    // Nothing is shared with this program, so it need not end first.
    if (!CreateProcessA(path, line, NULL, NULL, FALSE, 0, NULL, NULL, &start, &started)) {
        return "Windows did not start it";
    }
    CloseHandle(started.hThread);
    CloseHandle(started.hProcess);
    return NULL;
#elif defined(DESTRIER_IOS) || defined(DESTRIER_ANDROID)
    (void)path;
    return "a phone's apps are updated by their store";
#else
    // A child waits for this program to end: it reads a pipe whose other end
    // closes with it. An .app is opened as the Finder does.
    char app[4096];
    snprintf(app, sizeof app, "%s", path);
    char *inside = strstr(app, ".app/Contents/MacOS/");
    if (inside != NULL) {
        inside[4] = '\0';
    }
    int ends[2];
    if (pipe(ends) != 0) {
        return strerror(errno);
    }
    fcntl(ends[1], F_SETFD, FD_CLOEXEC);
    long most = sysconf(_SC_OPEN_MAX);
    int last = most > 0 && most < 65536 ? (int)most : 65536;
    fflush(stdout);
    fflush(stderr);
    pid_t child = fork();
    if (child < 0) {
        const char *problem = strerror(errno);
        close(ends[0]);
        close(ends[1]);
        return problem;
    }
    if (child == 0) {
        // Only async-signal-safe calls until `execl`.
        setsid();
        sigset_t none;
        sigemptyset(&none);
        sigprocmask(SIG_SETMASK, &none, NULL);
        signal(SIGPIPE, SIG_DFL);
        for (int file = 3; file < last; file++) {
            if (file != ends[0]) {
                close(file);
            }
        }
        char byte;
        ssize_t got;
        do {
            got = read(ends[0], &byte, 1);
        } while (got > 0 || (got < 0 && errno == EINTR));
        close(ends[0]);
        if (inside != NULL) {
            execl("/usr/bin/open", "open", "-n", app, (char *)NULL);
        }
        execl(path, path, (char *)NULL);
        _exit(127);
    }
    close(ends[0]);
    return NULL;
#endif
}

// What `updates` needs of the system. "program": the path this program was
// started from, asked once, since an update moves the file. "runs": whether
// the file `path` is a program ("yes" or "no"). "allow": makes it one, and
// "restart": starts it when this program has ended; both give "", or why not.
String *destrier_update_run(String *operation, String *path) {
    const char *name = operation->bytes;
    if (strcmp(name, "program") == 0) {
        static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
        static char own[4096];
        pthread_mutex_lock(&lock);
        if (own[0] == '\0') {
            program_path(own, sizeof own);
        }
        pthread_mutex_unlock(&lock);
        return string_from_c(own);
    }
    if (strcmp(name, "restart") == 0) {
        const char *problem = update_restart(path->bytes);
        return string_from_c(problem == NULL ? "" : problem);
    }
#ifdef DESTRIER_WINDOWS
    // Windows goes by the name.
    size_t length = strlen(path->bytes);
    bool program = length > 4 && strcmp(path->bytes + length - 4, ".exe") == 0;
    return string_from_c(strcmp(name, "runs") != 0 ? "" : program ? "yes" : "no");
#else
    struct stat about;
    bool found = stat(path->bytes, &about) == 0;
    if (strcmp(name, "runs") == 0) {
        return string_from_c(found && (about.st_mode & S_IXUSR) != 0 ? "yes" : "no");
    }
    if (!found || chmod(path->bytes, about.st_mode | S_IXUSR | S_IXGRP | S_IXOTH) != 0) {
        return string_from_c(strerror(errno));
    }
    return string_from_c("");
#endif
}
#endif

#ifdef DESTRIER_IOS_APP
// ----- An iOS app (`dst bundle --target ios`) ----------------------------------------
//
// The app starts in `destrier_ios_start` (the linker's entry point), which
// hands the main thread to UIKit through SDL (`SDL_RunApp`, from the app's
// Frameworks); SDL then calls the program's own `main` on that thread. The
// program's files go in the app's Documents folder.

#include <dlfcn.h>
#include <mach-o/dyld.h>

#ifdef DESTRIER_GRAPHICS
static void graphics_ios_early(void);
#endif

static int ios_program_main(int count, char **arguments) {
    setvbuf(stdout, NULL, _IOLBF, 0);
    const char *home = getenv("HOME");
    if (home != NULL) {
        char documents[4096];
        snprintf(documents, sizeof documents, "%s/Documents", home);
        mkdir(documents, 0755);
        setenv("DESTRIER_APP_DATA", documents, 0);
        if (chdir(documents) != 0) {
            fprintf(stderr, "cannot enter the app's folder %s\n", documents);
        }
    }
    extern int main(int, char **);
    return main(count, arguments);
}

__attribute__((visibility("default"), used)) int destrier_ios_start(int count,
                                                                    char **arguments) {
    char own[4096];
    uint32_t size = sizeof own;
    if (_NSGetExecutablePath(own, &size) != 0) {
        own[0] = '\0';
    }
    char *slash = strrchr(own, '/');
    if (slash != NULL) {
        *slash = '\0';
    }
    char path[4096 + 64];
    snprintf(path, sizeof path, "%s/Frameworks/SDL3.framework/SDL3", own);
    void *sdl = dlopen(path, RTLD_NOW | RTLD_GLOBAL);
    int (*run)(int, char **, int (*)(int, char **), void *) = NULL;
    if (sdl != NULL) {
        *(void **)&run = dlsym(sdl, "SDL_RunApp");
    }
    if (run == NULL) {
        fprintf(stderr, "cannot load SDL3 from %s: %s\n", path, dlerror());
        return 1;
    }
#ifdef DESTRIER_GRAPHICS
    // Push notifications' delegates, before UIKit starts (graphics.c).
    graphics_ios_early();
#endif
    return run(count, arguments, ios_program_main, NULL);
}
#endif
