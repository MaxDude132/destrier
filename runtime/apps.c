// What makes a program an app: Android, iOS, and updates.
// Part of the runtime of every program: see runtime.c.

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
