// The runtime's Windows build (`dst build --target windows`), compiled by
// MinGW-w64 with `-DDESTRIER_WINDOWS`: windowed apps cross-built from Linux
// or macOS.
//
// MinGW-w64 brings pthreads (winpthreads), dirent and most of unistd.h.
// These stand-ins give the rest of the POSIX calls the runtime makes
// Windows meanings: shared libraries through LoadLibrary, panics through
// GCC's own setjmp (no unwinding through generated frames), and no signals
// or terminal settings.

#ifndef DESTRIER_WIN32_H
#define DESTRIER_WIN32_H

#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#define NOGDI
#define NOUSER
#include <windows.h>
#include <shellapi.h>
// Words windows.h takes that the runtime uses as names.
#undef near
#undef far
#undef CreateWindow
#include <pthread.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <io.h>
#include <errno.h>
#include <direct.h>
#include <stdio.h>
#include <time.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <unistd.h>
#include <signal.h>
#include <dirent.h>

// Shared libraries.
#define RTLD_NOW 2
#define RTLD_LAZY 1
#define RTLD_LOCAL 0
#define RTLD_GLOBAL 0x100
static inline void *destrier_win_dlopen(const char *name, int mode) {
    (void)mode;
    if (name == NULL) {
        return (void *)GetModuleHandleA(NULL);
    }
    return (void *)LoadLibraryA(name);
}
#define dlopen destrier_win_dlopen
#define dlsym(library, name) ((void *)GetProcAddress((HMODULE)(library), (name)))
#define dlclose(library) FreeLibrary((HMODULE)(library))
static inline char *dlerror(void) {
    return "the library could not be loaded";
}

// Panics: GCC's setjmp keeps no signal mask and unwinds nothing.
typedef void *sigjmp_buf[5];
#define sigsetjmp(buffer, save) __builtin_setjmp(buffer)
#define siglongjmp(buffer, value) __builtin_longjmp(buffer, 1)

// Terminal settings: a password typed at the console is shown.
struct termios {
    int c_lflag;
};
#define ECHO 8
#define TCSANOW 0
#define tcgetattr(fd, settings) (-1)
#define tcsetattr(fd, when, settings) (-1)

// Files: no links to tell apart, nor to read.
#define lstat stat
#define readlink(path, into, room) (-1)

// C library functions MinGW's C runtime lacks.
#define rand_r destrier_win_rand_r
static inline int destrier_win_rand_r(unsigned *seed) {
    *seed = *seed * 1103515245u + 12345u;
    return (int)((*seed / 65536u) % 32768u);
}
static inline struct tm *destrier_win_gmtime_r(const time_t *seconds, struct tm *parts) {
    return gmtime_s(parts, seconds) == 0 ? parts : NULL;
}
#define gmtime_r destrier_win_gmtime_r
static inline struct tm *destrier_win_localtime_r(const time_t *seconds, struct tm *parts) {
    return localtime_s(parts, seconds) == 0 ? parts : NULL;
}
#define localtime_r destrier_win_localtime_r
#define strndup destrier_win_strndup
static inline char *destrier_win_strndup(const char *text, size_t most) {
    size_t length = strnlen(text, most);
    char *copy = malloc(length + 1);
    if (copy != NULL) {
        memcpy(copy, text, length);
        copy[length] = '\0';
    }
    return copy;
}
// Never freed: the pool's queues live as long as the program.
#define aligned_alloc(alignment, size) _aligned_malloc((size), (alignment))
#define mkdtemp destrier_win_mkdtemp
static inline char *destrier_win_mkdtemp(char *pattern) {
    if (_mktemp_s(pattern, strlen(pattern) + 1) != 0 || _mkdir(pattern) != 0) {
        return NULL;
    }
    return pattern;
}

// Text.
#define strsep destrier_win_strsep
static inline char *destrier_win_strsep(char **rest, const char *separators) {
    char *start = *rest;
    if (start == NULL) {
        return NULL;
    }
    char *end = start + strcspn(start, separators);
    if (*end != '\0') {
        *end = '\0';
        *rest = end + 1;
    } else {
        *rest = NULL;
    }
    return start;
}
#define fsync _commit
#ifndef X_OK
#define X_OK 0
#endif

// Programs started (ffmpeg): a pid_t holds the process's handle.
#define SIGKILL 9
#define waitpid destrier_win_waitpid
static inline pid_t destrier_win_waitpid(pid_t child, int *status, int options) {
    (void)options;
    HANDLE process = (HANDLE)(intptr_t)child;
    WaitForSingleObject(process, INFINITE);
    DWORD code = 0;
    GetExitCodeProcess(process, &code);
    CloseHandle(process);
    if (status != NULL) {
        *status = (int)code << 8;
    }
    return child;
}
#define kill destrier_win_kill
static inline int destrier_win_kill(pid_t child, int signal) {
    (void)signal;
    return TerminateProcess((HANDLE)(intptr_t)child, 1) ? 0 : -1;
}

// Renaming over a file replaces it, as on POSIX systems.
static inline int destrier_win_rename(const char *from, const char *to) {
    if (MoveFileExA(from, to, MOVEFILE_REPLACE_EXISTING | MOVEFILE_COPY_ALLOWED)) {
        return 0;
    }
    errno = GetLastError() == ERROR_FILE_NOT_FOUND || GetLastError() == ERROR_PATH_NOT_FOUND
                ? ENOENT
                : EACCES;
    return -1;
}
#define rename destrier_win_rename

// Deleting a folder as a file says so, as on POSIX systems.
static inline int destrier_win_unlink(const char *path) {
    int done = _unlink(path);
    if (done != 0) {
        DWORD kind = GetFileAttributesA(path);
        if (kind != INVALID_FILE_ATTRIBUTES && (kind & FILE_ATTRIBUTE_DIRECTORY) != 0) {
            errno = EISDIR;
        }
    }
    return done;
}
#define unlink destrier_win_unlink

// Folders: `mkdir` takes no mode.
#define mkdir(path, mode) _mkdir(path)

// The processor count, and the most files open at once.
#define _SC_NPROCESSORS_ONLN 84
#define _SC_OPEN_MAX 4
static inline long destrier_win_sysconf(int name) {
    if (name == _SC_NPROCESSORS_ONLN) {
        SYSTEM_INFO system;
        GetSystemInfo(&system);
        return (long)system.dwNumberOfProcessors;
    }
    return 2048;
}
#define sysconf destrier_win_sysconf

// Leaving the program: the first thread to leave sets the code. A panic on
// one thread and the script's end on another can both reach `exit`; on
// POSIX systems the first to reach `_exit` wins, but on Windows a second
// `exit` can end the process with its own code while the first runs the
// `atexit` work. Later ones here wait for the process to end instead.
#include <process.h>
static inline _Noreturn void destrier_win_exit(int code) {
    static volatile LONG leaving = 0;
    if (InterlockedCompareExchange(&leaving, 1, 0) != 0) {
        for (;;) {
            Sleep(INFINITE);
        }
    }
    // The `atexit` work and flushing, then the end with this code: through
    // `ExitProcess`, threads still running could end it with another.
    _cexit();
    TerminateProcess(GetCurrentProcess(), (UINT)code);
    for (;;) {
        Sleep(INFINITE);
    }
}
#define exit destrier_win_exit

#endif
