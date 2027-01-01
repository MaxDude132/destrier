// The log, and files read and written.
// Part of the runtime of every program: see runtime.c.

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
