// The runtime's browser build (`dst build --target web`), compiled to
// WebAssembly against wasi-libc with `-DDESTRIER_WEB`.
//
// A browser page runs the program on one thread: the pool has no workers,
// so every block runs its nodes in order on the calling thread (which the
// pool already does when it is busy). These stand-ins give the runtime's
// pthread, signal and shared-library calls single-threaded meanings, so the
// rest of runtime.c compiles unchanged.
//
// A panic has no `sigsetjmp` boundary to land on: it goes to the page's
// JavaScript (`destrier_web_panic`), which throws, unwinding the WebAssembly
// stack to whatever started the work (the program's start or one event).

#ifndef DESTRIER_WEB_H
#define DESTRIER_WEB_H

#include <stdint.h>
#include <stddef.h>
#include <sys/types.h>  // wasi-libc's own pthread types come first
#include <unistd.h>

// One page, one program: there is no process id to tell temporary files apart.
#define getpid() 1

#define DESTRIER_WEB_IMPORT(name) __attribute__((import_module("destrier"), import_name(name)))

// Threads: none are ever started. wasi-libc declares some pthread types of
// its own, so these are renamed.
#define pthread_mutex_t destrier_web_mutex_t
#define pthread_cond_t destrier_web_cond_t
#define pthread_once_t destrier_web_once_t
#define pthread_t destrier_web_thread_t
#define pthread_attr_t destrier_web_attr_t
typedef int pthread_mutex_t;
typedef int pthread_cond_t;
typedef int pthread_once_t;
typedef int pthread_t;
typedef int pthread_attr_t;
#define PTHREAD_MUTEX_INITIALIZER 0
#define PTHREAD_COND_INITIALIZER 0
#define PTHREAD_ONCE_INIT 0
#define PTHREAD_CREATE_DETACHED 1
static inline int pthread_mutex_init(pthread_mutex_t *m, const void *a) { (void)m; (void)a; return 0; }
static inline int pthread_mutex_lock(pthread_mutex_t *m) { (void)m; return 0; }
static inline int pthread_mutex_unlock(pthread_mutex_t *m) { (void)m; return 0; }
static inline int pthread_cond_init(pthread_cond_t *c, const void *a) { (void)c; (void)a; return 0; }
static inline int pthread_cond_wait(pthread_cond_t *c, pthread_mutex_t *m) { (void)c; (void)m; return 0; }
static inline int pthread_cond_signal(pthread_cond_t *c) { (void)c; return 0; }
static inline int pthread_cond_broadcast(pthread_cond_t *c) { (void)c; return 0; }
static inline int pthread_once(pthread_once_t *once, void (*run)(void)) {
    if (*once == 0) {
        *once = 1;
        run();
    }
    return 0;
}
static inline int pthread_attr_init(pthread_attr_t *a) { (void)a; return 0; }
static inline int pthread_attr_destroy(pthread_attr_t *a) { (void)a; return 0; }
static inline int pthread_attr_setstacksize(pthread_attr_t *a, size_t s) { (void)a; (void)s; return 0; }
static inline int pthread_attr_setdetachstate(pthread_attr_t *a, int d) { (void)a; (void)d; return 0; }
static inline int pthread_create(pthread_t *t, const pthread_attr_t *a, void *(*f)(void *), void *x) {
    (void)t; (void)a; (void)f; (void)x;
    return 1;  // the callers fall back to the calling thread
}
static inline int pthread_join(pthread_t t, void **r) { (void)t; (void)r; return 0; }

// Panic boundaries: a panic never comes back to one (see above).
typedef int sigjmp_buf[1];
#define sigsetjmp(buffer, save) ((void)(buffer), (void)(save), 0)
DESTRIER_WEB_IMPORT("panic") _Noreturn void destrier_web_panic(const char *message, int32_t length);
#define siglongjmp(buffer, value) __builtin_trap()

// Time zones: the browser's, and the changes of a zone of the database,
// as the page's script works them out with `Intl` (there are no zone
// files). `zone_changes` gives how many numbers they take (-1 for a zone
// the browser does not know); `zone_copy` then writes them as doubles.
DESTRIER_WEB_IMPORT("local_zone") int32_t destrier_web_local_zone(char *into, int32_t room);
DESTRIER_WEB_IMPORT("zone_changes") int32_t destrier_web_zone_changes(const char *name, int32_t length);
DESTRIER_WEB_IMPORT("zone_copy") void destrier_web_zone_copy(double *into);

// Shared libraries: never found, so the http module reports it missing.
#define RTLD_NOW 0
#define RTLD_LOCAL 0
static inline void *dlopen(const char *name, int flags) { (void)name; (void)flags; return NULL; }
static inline void *dlsym(void *library, const char *name) { (void)library; (void)name; return NULL; }

#endif
