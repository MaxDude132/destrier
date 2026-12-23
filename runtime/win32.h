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
#ifdef DESTRIER_SERVER
// The web server's poller: epoll's calls for Winsock (wepoll, BSD-2-Clause,
// runtime/wepoll). First, as it sets up the Windows headers its own way.
#include "wepoll.c"
#endif
#ifndef _WIN32_WINNT
#define _WIN32_WINNT 0x0A00
#endif
// Sockets (Winsock 2) come before windows.h.
#include <winsock2.h>
#include <ws2tcpip.h>
#include <afunix.h>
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
#include <fcntl.h>
#include <stdarg.h>
#include <limits.h>
#include <stdbool.h>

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
// The same for the parsers' failures (statements.c, redis_tables.c): MinGW's
// setjmp/longjmp unwind the frames between through Windows' unwinder, which
// fails (0xC00000FF) on the stacks Destrier runs code on. Names of their
// own, as a later <setjmp.h> may define `setjmp` again.
#define destrier_setjmp(buffer) __builtin_setjmp((void **)(buffer))
#define destrier_longjmp(buffer, value) __builtin_longjmp((void **)(buffer), 1)

// Terminal settings: only echo, through the console's input mode (a
// password typed is not shown).
typedef DWORD tcflag_t;
struct termios {
    tcflag_t c_lflag;
};
#define ECHO ENABLE_ECHO_INPUT
#define TCSANOW 0
static inline int tcgetattr(int fd, struct termios *settings) {
    DWORD mode = 0;
    if (!GetConsoleMode((HANDLE)_get_osfhandle(fd), &mode)) {
        return -1;
    }
    settings->c_lflag = mode;
    return 0;
}
static inline int tcsetattr(int fd, int when, const struct termios *settings) {
    (void)when;
    return SetConsoleMode((HANDLE)_get_osfhandle(fd), settings->c_lflag) ? 0 : -1;
}

// One line of `stream`, grown as needed (POSIX's getline).
static inline ssize_t destrier_win_getline(char **line, size_t *size, FILE *stream) {
    size_t length = 0;
    for (;;) {
        int got = fgetc(stream);
        if (got == EOF) {
            break;
        }
        if (*line == NULL || length + 2 > *size) {
            size_t room = *size < 64 ? 64 : *size * 2;
            char *grown = realloc(*line, room);
            if (grown == NULL) {
                return -1;
            }
            *line = grown;
            *size = room;
        }
        (*line)[length++] = (char)got;
        if (got == '\n') {
            break;
        }
    }
    if (length == 0) {
        return -1;
    }
    (*line)[length] = '\0';
    return (ssize_t)length;
}
#define getline destrier_win_getline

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

// The environment.
static inline int destrier_win_setenv(const char *name, const char *value, int replace) {
    if (!replace && getenv(name) != NULL) {
        return 0;
    }
    return _putenv_s(name, value) == 0 ? 0 : -1;
}
#define setenv destrier_win_setenv

// Text.
#define memmem destrier_win_memmem
static inline void *destrier_win_memmem(const void *haystack, size_t length, const void *needle,
                                        size_t needle_length) {
    if (needle_length == 0) {
        return (void *)haystack;
    }
    const char *start = haystack;
    const char *wanted = needle;
    for (size_t at = 0; at + needle_length <= length; at++) {
        const char *found = memchr(start + at, wanted[0], length - at - needle_length + 1);
        if (found == NULL) {
            return NULL;
        }
        at = (size_t)(found - start);
        if (memcmp(found, wanted, needle_length) == 0) {
            return (void *)found;
        }
    }
    return NULL;
}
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

// Renaming over a file replaces it, as on POSIX systems. Windows refuses
// while another program has the file open (one that reads it, an antivirus),
// which is mostly over at once: tried again for up to a second.
static inline int destrier_win_rename(const char *from, const char *to) {
    for (int waited = 0;; waited += 10) {
        if (MoveFileExA(from, to, MOVEFILE_REPLACE_EXISTING | MOVEFILE_COPY_ALLOWED)) {
            return 0;
        }
        DWORD error = GetLastError();
        if (error == ERROR_FILE_NOT_FOUND || error == ERROR_PATH_NOT_FOUND) {
            errno = ENOENT;
            return -1;
        }
        // A folder or a read-only file stays refused.
        DWORD kind = GetFileAttributesA(to);
        bool open_elsewhere =
            (error == ERROR_ACCESS_DENIED || error == ERROR_SHARING_VIOLATION) &&
            (kind == INVALID_FILE_ATTRIBUTES ||
             (kind & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_READONLY)) == 0);
        if (!open_elsewhere || waited >= 1000) {
            errno = EACCES;
            return -1;
        }
        Sleep(10);
    }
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

// Files open in binary (no line endings changed) and are not inherited by
// programs started (O_CLOEXEC).
#ifndef O_CLOEXEC
#define O_CLOEXEC _O_NOINHERIT
#endif
static inline int destrier_win_open(const char *path, int flags, ...) {
    int mode = 0;
    if ((flags & O_CREAT) != 0) {
        va_list arguments;
        va_start(arguments, flags);
        mode = va_arg(arguments, int);
        va_end(arguments);
    }
    return _open(path, flags | _O_BINARY, mode);
}
#define open destrier_win_open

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

// ----- Sockets ----------------------------------------------------------------
//
// Winsock's sockets are handles, not file descriptors: they are closed with
// `closesocket` (the runtime's `socket_close`), and their calls report
// problems through `WSAGetLastError`, not `errno`. These wrappers set
// `errno` as POSIX calls do, so the runtime reads both the same way. A
// socket's handle fits an `int`, as Windows keeps them below 2^24.

// `errno` from Winsock's last problem.
static inline void destrier_win_socket_errno(void) {
    switch (WSAGetLastError()) {
    case WSAEWOULDBLOCK:
        errno = EAGAIN;
        break;
    case WSAEINTR:
        errno = EINTR;
        break;
    case WSAEINPROGRESS:
    case WSAEALREADY:
        errno = EINPROGRESS;
        break;
    case WSAECONNRESET:
    case WSAECONNABORTED:
    case WSAENETRESET:
        errno = ECONNRESET;
        break;
    case WSAECONNREFUSED:
        errno = ECONNREFUSED;
        break;
    case WSAETIMEDOUT:
        errno = ETIMEDOUT;
        break;
    case WSAENOTCONN:
    case WSAESHUTDOWN:
        errno = EPIPE;
        break;
    case WSAEADDRINUSE:
        errno = EADDRINUSE;
        break;
    case WSAEHOSTUNREACH:
    case WSAENETUNREACH:
        errno = EHOSTUNREACH;
        break;
    case WSAEMFILE:
        errno = EMFILE;
        break;
    case WSAENOTSOCK:
        errno = EBADF;
        break;
    default:
        errno = EIO;
        break;
    }
}

// What went wrong with a socket, in the words other systems have: the C
// library of Windows calls most of these an "Unknown error".
static inline const char *destrier_win_strerror(int problem) {
    switch (problem) {
    case ECONNRESET:
        return "Connection reset by peer";
    case ECONNREFUSED:
        return "Connection refused";
    case ETIMEDOUT:
        return "Connection timed out";
    case EADDRINUSE:
        return "Address already in use";
    case EHOSTUNREACH:
        return "No route to host";
    default:
        return strerror(problem);
    }
}
#define strerror destrier_win_strerror

// Winsock starts before the first socket (`destrier_main`).
static inline void destrier_win_sockets_start(void) {
    WSADATA data;
    WSAStartup(MAKEWORD(2, 2), &data);
}

#ifndef MSG_NOSIGNAL
#define MSG_NOSIGNAL 0
#endif
#ifndef SOCK_CLOEXEC
#define SOCK_CLOEXEC 0
#endif
#ifndef SOCK_NONBLOCK
#define SOCK_NONBLOCK 0
#endif
#ifndef SHUT_WR
#define SHUT_RD SD_RECEIVE
#define SHUT_WR SD_SEND
#define SHUT_RDWR SD_BOTH
#endif

static inline int destrier_win_socket(int family, int kind, int protocol) {
    SOCKET made = socket(family, kind, protocol);
    if (made == INVALID_SOCKET) {
        destrier_win_socket_errno();
        return -1;
    }
    return (int)made;
}
#define socket destrier_win_socket

static inline int destrier_win_connect(int fd, const struct sockaddr *to, int length) {
    if (connect((SOCKET)fd, to, length) != 0) {
        destrier_win_socket_errno();
        // A socket that does not block is connecting, as POSIX says it.
        if (errno == EAGAIN) {
            errno = EINPROGRESS;
        }
        return -1;
    }
    return 0;
}
#define connect destrier_win_connect

// "localhost" names ::1 first on Windows, and a refused connection there
// takes about two seconds (Windows sends the SYN again before it gives up),
// while servers such as Redis listen on 127.0.0.1 only: IPv4 goes first.
// The answers are copied (one block each, freed by the freeaddrinfo below),
// so the list Windows made is never relinked.
static inline int destrier_win_getaddrinfo(const char *node, const char *service,
                                           const struct addrinfo *hints,
                                           struct addrinfo **found) {
    struct addrinfo *system = NULL;
    int result = getaddrinfo(node, service, hints, &system);
    if (result != 0) {
        return result;
    }
    bool local = node != NULL && _stricmp(node, "localhost") == 0;
    struct addrinfo *first = NULL, **end = &first;
    for (int round = 0; round < 2; round++) {
        for (struct addrinfo *each = system; each != NULL; each = each->ai_next) {
            bool ipv4 = each->ai_family == AF_INET;
            if (local ? (round == 0) != ipv4 : round == 1) {
                continue;
            }
            struct addrinfo *copy = malloc(sizeof *copy + each->ai_addrlen);
            if (copy == NULL) {
                continue;
            }
            *copy = *each;
            copy->ai_canonname = NULL;
            copy->ai_addr = (struct sockaddr *)(copy + 1);
            memcpy(copy->ai_addr, each->ai_addr, each->ai_addrlen);
            copy->ai_next = NULL;
            *end = copy;
            end = &copy->ai_next;
        }
    }
    freeaddrinfo(system);
    *found = first;
    return first == NULL ? EAI_MEMORY : 0;
}

static inline void destrier_win_freeaddrinfo(struct addrinfo *list) {
    while (list != NULL) {
        struct addrinfo *next = list->ai_next;
        free(list);
        list = next;
    }
}
#define getaddrinfo destrier_win_getaddrinfo
#define freeaddrinfo destrier_win_freeaddrinfo

static inline int destrier_win_accept(int fd, struct sockaddr *from, socklen_t *length) {
    SOCKET made = accept((SOCKET)fd, from, length);
    if (made == INVALID_SOCKET) {
        destrier_win_socket_errno();
        return -1;
    }
    return (int)made;
}
#define accept destrier_win_accept

static inline ssize_t destrier_win_send(int fd, const void *bytes, size_t length, int flags) {
    int most = length > INT_MAX ? INT_MAX : (int)length;
    int sent = send((SOCKET)fd, (const char *)bytes, most, flags);
    if (sent == SOCKET_ERROR) {
        destrier_win_socket_errno();
        return -1;
    }
    return sent;
}
#define send destrier_win_send

// Reading only what has come (POSIX's MSG_DONTWAIT): Winsock has no such
// flag, so the socket is asked first whether it can be read.
#define MSG_DONTWAIT 0x40000000
static inline ssize_t destrier_win_recv(int fd, void *into, size_t length, int flags) {
    if ((flags & MSG_DONTWAIT) != 0) {
        flags &= ~MSG_DONTWAIT;
        WSAPOLLFD wanted = {(SOCKET)fd, POLLRDNORM, 0};
        int ready = WSAPoll(&wanted, 1, 0);
        if (ready == 0) {
            errno = EAGAIN;
            return -1;
        }
    }
    int most = length > INT_MAX ? INT_MAX : (int)length;
    int got = recv((SOCKET)fd, (char *)into, most, flags);
    if (got == SOCKET_ERROR) {
        destrier_win_socket_errno();
        return -1;
    }
    return got;
}
#define recv destrier_win_recv

static inline ssize_t destrier_win_sendto(int fd, const void *bytes, size_t length, int flags,
                                          const struct sockaddr *to, int size) {
    int sent = sendto((SOCKET)fd, (const char *)bytes, (int)length, flags, to, size);
    if (sent == SOCKET_ERROR) {
        destrier_win_socket_errno();
        return -1;
    }
    return sent;
}
#define sendto destrier_win_sendto

static inline ssize_t destrier_win_recvfrom(int fd, void *into, size_t length, int flags,
                                            struct sockaddr *from, socklen_t *size) {
    int got = recvfrom((SOCKET)fd, (char *)into, (int)length, flags, from, size);
    if (got == SOCKET_ERROR) {
        destrier_win_socket_errno();
        return -1;
    }
    return got;
}
#define recvfrom destrier_win_recvfrom

// Options: a time limit is a DWORD of milliseconds, not a timeval.
static inline int destrier_win_setsockopt(int fd, int level, int name, const void *value,
                                          socklen_t length) {
    if (level == SOL_SOCKET && (name == SO_RCVTIMEO || name == SO_SNDTIMEO) &&
        length == sizeof(struct timeval)) {
        const struct timeval *limit = value;
        DWORD milliseconds = (DWORD)(limit->tv_sec * 1000 + limit->tv_usec / 1000);
        return setsockopt((SOCKET)fd, level, name, (const char *)&milliseconds,
                          sizeof milliseconds);
    }
    if (setsockopt((SOCKET)fd, level, name, (const char *)value, length) != 0) {
        destrier_win_socket_errno();
        return -1;
    }
    return 0;
}
#define setsockopt destrier_win_setsockopt

static inline int destrier_win_getsockopt(int fd, int level, int name, void *value,
                                          socklen_t *length) {
    if (getsockopt((SOCKET)fd, level, name, (char *)value, length) != 0) {
        destrier_win_socket_errno();
        return -1;
    }
    return 0;
}
#define getsockopt destrier_win_getsockopt

static inline int destrier_win_bind(int fd, const struct sockaddr *at, int length) {
    if (bind((SOCKET)fd, at, length) != 0) {
        destrier_win_socket_errno();
        return -1;
    }
    return 0;
}
#define bind destrier_win_bind

static inline int destrier_win_listen(int fd, int backlog) {
    if (listen((SOCKET)fd, backlog) != 0) {
        destrier_win_socket_errno();
        return -1;
    }
    return 0;
}
#define listen destrier_win_listen

static inline int destrier_win_shutdown(int fd, int how) {
    return shutdown((SOCKET)fd, how) == 0 ? 0 : -1;
}
#define shutdown destrier_win_shutdown

static inline int destrier_win_getsockname(int fd, struct sockaddr *at, socklen_t *length) {
    return getsockname((SOCKET)fd, at, length) == 0 ? 0 : -1;
}
#define getsockname destrier_win_getsockname

static inline int destrier_win_getpeername(int fd, struct sockaddr *at, socklen_t *length) {
    return getpeername((SOCKET)fd, at, length) == 0 ? 0 : -1;
}
#define getpeername destrier_win_getpeername

// Waiting on sockets (only sockets: Windows has no poll for pipes).
static inline int destrier_win_poll(struct pollfd *wanted, unsigned long count, int timeout) {
    int ready = WSAPoll(wanted, count, timeout);
    if (ready == SOCKET_ERROR) {
        destrier_win_socket_errno();
        return -1;
    }
    return ready;
}
#define poll destrier_win_poll

// Pieces sent together (POSIX's sendmsg, with only its pieces).
struct iovec {
    void *iov_base;
    size_t iov_len;
};
struct msghdr {
    void *msg_name;
    int msg_namelen;
    struct iovec *msg_iov;
    size_t msg_iovlen;
    void *msg_control;
    size_t msg_controllen;
    int msg_flags;
};
static inline ssize_t destrier_win_sendmsg(int fd, const struct msghdr *message, int flags) {
    (void)flags;
    WSABUF buffers[8];
    DWORD count = message->msg_iovlen < 8 ? (DWORD)message->msg_iovlen : 8;
    for (DWORD index = 0; index < count; index++) {
        buffers[index].buf = (char *)message->msg_iov[index].iov_base;
        buffers[index].len = (ULONG)message->msg_iov[index].iov_len;
    }
    DWORD sent = 0;
    if (WSASend((SOCKET)fd, buffers, count, &sent, 0, NULL, NULL) != 0) {
        destrier_win_socket_errno();
        return -1;
    }
    return (ssize_t)sent;
}
#define sendmsg destrier_win_sendmsg

// Two connected sockets (POSIX's socketpair, or a pipe the server's poller
// can watch): through a listener on the loopback address, closed after.
static inline int destrier_win_socketpair(int ends[2]) {
    SOCKET listener = socket(AF_INET, SOCK_STREAM, IPPROTO_TCP);
    if (listener == INVALID_SOCKET) {
        destrier_win_socket_errno();
        return -1;
    }
    struct sockaddr_in address;
    memset(&address, 0, sizeof address);
    address.sin_family = AF_INET;
    address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    int length = sizeof address;
    SOCKET one = INVALID_SOCKET, other = INVALID_SOCKET;
    if (bind(listener, (struct sockaddr *)&address, sizeof address) == 0 &&
        getsockname(listener, (struct sockaddr *)&address, &length) == 0 &&
        listen(listener, 1) == 0) {
        one = socket(AF_INET, SOCK_STREAM, IPPROTO_TCP);
        if (one != INVALID_SOCKET &&
            connect(one, (struct sockaddr *)&address, sizeof address) == 0) {
            other = accept(listener, NULL, NULL);
        }
    }
    if (other == INVALID_SOCKET) {
        destrier_win_socket_errno();
        if (one != INVALID_SOCKET) {
            closesocket(one);
        }
        closesocket(listener);
        return -1;
    }
    closesocket(listener);
    BOOL yes = TRUE;
    setsockopt(one, IPPROTO_TCP, TCP_NODELAY, (const char *)&yes, sizeof yes);
    setsockopt(other, IPPROTO_TCP, TCP_NODELAY, (const char *)&yes, sizeof yes);
    ends[0] = (int)other;
    ends[1] = (int)one;
    return 0;
}

static inline int socket_close(int fd) {
    return closesocket((SOCKET)fd) == 0 ? 0 : -1;
}

// A socket that does not block, or blocks again.
static inline int socket_blocking(int fd, int blocking) {
    u_long mode = blocking ? 0 : 1;
    return ioctlsocket((SOCKET)fd, FIONBIO, &mode) == 0 ? 0 : -1;
}

// Leaving the program: the first thread to leave sets the code. A panic on
// one thread and the script's end on another can both reach `exit`; on
// POSIX systems the first to reach `_exit` wins, but on Windows a second
// `exit` can end the process with its own code while the first runs the
// `atexit` work. Later ones here wait for the process to end instead.
//
// `_cexit` runs the `atexit` work, last registered first. What the C
// libraries registered before the program started (the pthread library's
// end, thread variables) comes after the runtime's own, while the pool's
// threads still run: about 1 program in 4000 then crashed at its end
// (0xC0000409). `destrier_win_leave`, registered before any other work of
// the runtime, ends the process between the two.
#include <process.h>
static volatile LONG destrier_win_leaving = 0;
static UINT destrier_win_code = 0;
static inline void destrier_win_leave(void) {
    // Reached without `destrier_win_exit` (a library's own `exit`): the code
    // is not known here, and the C library goes on as it does.
    if (destrier_win_leaving != 0) {
        fflush(NULL);
        TerminateProcess(GetCurrentProcess(), destrier_win_code);
    }
}
static inline _Noreturn void destrier_win_exit(int code) {
    if (InterlockedCompareExchange(&destrier_win_leaving, 1, 0) != 0) {
        for (;;) {
            Sleep(INFINITE);
        }
    }
    destrier_win_code = (UINT)code;
    // Through `ExitProcess`, threads still running could end the process
    // with another code.
    _cexit();
    TerminateProcess(GetCurrentProcess(), (UINT)code);
    for (;;) {
        Sleep(INFINITE);
    }
}
#define exit destrier_win_exit

#endif
