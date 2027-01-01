// The parts of the runtime that read strangers' bytes, given random ones by
// libFuzzer while AddressSanitizer and UndefinedBehaviorSanitizer watch:
//
//     fuzz/run.sh [seconds] [target...]
//
// Compiled once for each target, named by FUZZ: what it is given is that
// target's input alone, so that an input that stopped it can be sent as it is.

#define DESTRIER_HTTP_OWN 1
#define DESTRIER_OBSERVE 1
#define DESTRIER_SERVER 1
#define DESTRIER_IMAGES 1
#define DESTRIER_ZIP 1
#define DESTRIER_HTML 1

// The runtime of every program, in the order of `RUNTIME` in src/driver.rs.
#include "../runtime/runtime.c"
#include "../runtime/strings.c"
#include "../runtime/integers.c"
#include "../runtime/stores.c"
#include "../runtime/files.c"
#include "../runtime/values.c"
#include "../runtime/library.c"
#include "../runtime/fields.c"
#include "../runtime/json.c"
#include "../runtime/http.c"
#include "../runtime/collections.c"
#include "../runtime/generators.c"
#include "../runtime/pool.c"
#include "../runtime/pages.c"
#include "../runtime/programs.c"
#include "../runtime/probes.c"
#include "../runtime/apps.c"
#include "../runtime/regex.c"
#include "../runtime/ryu.c"
#include "../runtime/math.c"
// What some programs add.
#include "../runtime/observe.c"
#include "../runtime/server.c"
#include "../runtime/images.c"
#include "../runtime/zip.c"
#include "../runtime/html.c"

// What a compiled program gives the runtime.
const int32_t destrier_probe_mode = 0;
const int64_t destrier_probe_count = 0;
int64_t destrier_coverage_counts[1];

// The targets, by the names run.sh gives FUZZ.
#define request 1
#define multipart 2
#define frame 3
#define json 4
#define unzip 5
#define gunzip 6
#define html 7
#define image 8
#define regex 9

__attribute__((unused)) static const TypeInfo text_type = {sizeof(String *), destrier_retain_slot,
                                                           destrier_release_slot};

__attribute__((unused)) static WebConnection connection_with(const uint8_t *bytes, size_t length) {
    WebConnection connection = {0};
    connection.socket = -1;
    connection.parsing = true;
    connection.buffer = malloc(length + 1);
    memcpy(connection.buffer, bytes, length);
    connection.buffer[length] = '\0';
    connection.capacity = length + 1;
    connection.end = length;
    return connection;
}

__attribute__((unused)) static void answered(const char *operation, String *bytes) {
    String *named = destrier_string_new(operation, (int64_t)strlen(operation));
#if FUZZ == unzip || FUZZ == gunzip
    destrier_release((Object *)destrier_zip_run(named, bytes));
#elif FUZZ == html
    destrier_release((Object *)destrier_html_run(named, bytes));
#elif FUZZ == image
    destrier_release((Object *)destrier_image_run(named, bytes));
#endif
    destrier_release((Object *)named);
}

int LLVMFuzzerTestOneInput(const uint8_t *bytes, size_t length) {
#if FUZZ == request
    WebConnection connection = connection_with(bytes, length);
    WebRequest read = {0};
    while (web_read_request(&connection, &read) == 1) {
        web_request_free(&read);
        memset(&read, 0, sizeof read);
    }
    web_request_free(&read);
    free(connection.buffer);
    free(connection.chunks.bytes);
#elif FUZZ == multipart
    WebText parts = {0};
    char **files = NULL;
    size_t count = 0;
    const char *type = "multipart/form-data; boundary=x";
    if (web_multipart_count(type, (const char *)bytes, length) < 20) {
        web_multipart(type, (const char *)bytes, length, &parts, &files, &count);
    }
    for (size_t index = 0; index < count; index++) {
        unlink(files[index]);
        free(files[index]);
    }
    free(files);
    free(parts.bytes);
#elif FUZZ == frame
    WebConnection connection = connection_with(bytes, length);
    for (;;) {
        char *payload = NULL;
        size_t size = 0;
        bool final = false;
        int opcode = web_read_frame(&connection, &payload, &size, &final);
        free(payload);
        if (opcode < 0) {
            break;
        }
    }
    free(connection.buffer);
#else
    // Text is checked before it is one; bytes may be anything.
    bool is_text = FUZZ == json || FUZZ == html || FUZZ == regex;
    if (is_text && !destrier_utf8_valid((const char *)bytes, length)) {
        return -1;
    }
    String *given = destrier_string_new((const char *)bytes, (int64_t)length);
#if FUZZ == json
    destrier_release((Object *)destrier_json_tokens(given, &text_type));
#elif FUZZ == unzip
    answered("list", given);
    answered("whole 1000000", given);
#elif FUZZ == gunzip
    answered("gunzip", given);
#elif FUZZ == html
    answered("tree", given);
    answered("unescape", given);
#elif FUZZ == image
    answered("info", given);
    answered("resize fit 8 8 - 80", given);
#elif FUZZ == regex
    // A pattern, and after a line break the text it looks in.
    const char *line = memchr(given->bytes, '\n', length);
    size_t end = line == NULL ? length : (size_t)(line - given->bytes);
    String *pattern = destrier_string_new(given->bytes, (int64_t)end);
    String *problem = destrier_regex_error(pattern);
    if (problem->length == 0 && line != NULL) {
        String *text = destrier_string_new(line + 1, (int64_t)(length - end - 1));
        const TypeInfo numbers = {sizeof(int64_t), destrier_retain_int_slot,
                                  destrier_release_int_slot};
        destrier_release((Object *)destrier_regex_run(pattern, text, small_word(0), small_word(1), &numbers));
        destrier_release((Object *)text);
    }
    destrier_release((Object *)problem);
    destrier_release((Object *)pattern);
#endif
    destrier_release((Object *)given);
#endif
    return 0;
}
