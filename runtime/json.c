// JSON read and written.
// Part of the runtime of every program: see runtime.c.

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
