// The program among others: its arguments, and the programs it runs.
// Part of the runtime of every program: see runtime.c.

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
