// What the types of text, bytes and numbers offer, folders and time zones.
// Part of the runtime of every program: see runtime.c.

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

static int64_t utf8_sequence(const unsigned char *bytes, int64_t at, int64_t length);

// Whether bytes are text: UTF-8 without a zero byte.
bool destrier_utf8_valid(const char *bytes, size_t length) {
    for (int64_t at = 0; at < (int64_t)length;) {
        int64_t size = bytes[at] == 0
            ? 0
            : utf8_sequence((const unsigned char *)bytes, at, (int64_t)length);
        if (size == 0) {
            return false;
        }
        at += size;
    }
    return true;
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
