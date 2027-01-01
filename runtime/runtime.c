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
