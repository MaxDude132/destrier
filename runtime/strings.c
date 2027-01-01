// Strings: made, joined, compared, and hashed.
// Part of the runtime of every program: see runtime.c.

// ----- Strings ---------------------------------------------------------------

String *destrier_string_new(const char *bytes, int64_t length) {
    String *string = destrier_allocate((int64_t)sizeof(String) + length + 1, NULL);
    string->length = length;
    memcpy(string->bytes, bytes, (size_t)length);
    string->bytes[length] = '\0';
    return string;
}

static String *string_from_c(const char *text) {
    return destrier_string_new(text, (int64_t)strlen(text));
}

String *destrier_string_concat(String *left, String *right) {
    int64_t length = left->length + right->length;
    String *string = destrier_allocate((int64_t)sizeof(String) + length + 1, NULL);
    string->length = length;
    memcpy(string->bytes, left->bytes, (size_t)left->length);
    memcpy(string->bytes + left->length, right->bytes, (size_t)right->length);
    string->bytes[length] = '\0';
    return string;
}

// The pieces of an interpolated string joined at once, without the strings
// in between that joining them two by two would make. Releases the pieces.
String *destrier_string_concat_all(String **pieces, int64_t count) {
    int64_t length = 0;
    for (int64_t index = 0; index < count; index++) {
        length += pieces[index]->length;
    }
    String *string = destrier_allocate((int64_t)sizeof(String) + length + 1, NULL);
    string->length = length;
    int64_t written = 0;
    for (int64_t index = 0; index < count; index++) {
        memcpy(string->bytes + written, pieces[index]->bytes, (size_t)pieces[index]->length);
        written += pieces[index]->length;
        destrier_release(pieces[index]);
    }
    string->bytes[length] = '\0';
    return string;
}

// The memory an object may grow into without moving, when the allocator
// says (0 when it does not).
static inline size_t object_room(const void *object) {
#if defined(DESTRIER_MIMALLOC)
    return mi_usable_size(object);
#elif defined(__GLIBC__)
    return malloc_usable_size((void *)object);
#elif defined(__APPLE__)
    return malloc_size(object);
#else
    (void)object;
    return 0;
#endif
}

// An interpolated string whose first piece is a string the code gives up
// (`"{out},"` reading `out` for the last time, see reuse.rs): when nothing
// else holds that string, the other pieces are added to its end in place,
// growing it by half again when it is full, so that text built a piece at a
// time (the JSON writers, json.rs) takes linear time instead of copying
// everything written so far at every step. Otherwise it joins the pieces as
// `destrier_string_concat_all` does. Releases the pieces.
String *destrier_string_append_all(String **pieces, int64_t count) {
    String *first = pieces[0];
    if (atomic_load_explicit(&first->header.count, memory_order_acquire) != 1) {
        return destrier_string_concat_all(pieces, count);
    }
    int64_t length = first->length;
    for (int64_t index = 1; index < count; index++) {
        length += pieces[index]->length;
    }
    size_t needed = sizeof(String) + (size_t)length + 1;
    if (object_room(first) < needed) {
        first = object_resize(first, needed + needed / 2);
    }
    int64_t written = first->length;
    for (int64_t index = 1; index < count; index++) {
        memcpy(first->bytes + written, pieces[index]->bytes, (size_t)pieces[index]->length);
        written += pieces[index]->length;
        destrier_release(pieces[index]);
    }
    first->length = length;
    first->bytes[length] = '\0';
    return first;
}

bool destrier_string_equal(String *left, String *right) {
    return left->length == right->length &&
           memcmp(left->bytes, right->bytes, (size_t)left->length) == 0;
}

// Byte order, which for UTF-8 is the order of code points.
// Byte order (memcmp's, so code point order for UTF-8), compared 8 bytes at
// a time: map keys and sorted strings are mostly short, where a call to
// memcmp costs more than the comparison.
static inline int64_t string_order(const String *left, const String *right) {
    if (left == right) {
        return 0;
    }
    int64_t shorter = left->length < right->length ? left->length : right->length;
    int64_t index = 0;
    for (; index + 8 <= shorter; index += 8) {
        uint64_t a, b;
        memcpy(&a, left->bytes + index, 8);
        memcpy(&b, right->bytes + index, 8);
        if (a != b) {
            a = __builtin_bswap64(a);
            b = __builtin_bswap64(b);
            return a < b ? -1 : 1;
        }
    }
    if (index < shorter && shorter >= 8) {
        // The last 8 bytes, whose start was already found equal.
        uint64_t a, b;
        memcpy(&a, left->bytes + shorter - 8, 8);
        memcpy(&b, right->bytes + shorter - 8, 8);
        if (a != b) {
            a = __builtin_bswap64(a);
            b = __builtin_bswap64(b);
            return a < b ? -1 : 1;
        }
        index = shorter;
    }
    for (; index < shorter; index++) {
        unsigned char a = (unsigned char)left->bytes[index];
        unsigned char b = (unsigned char)right->bytes[index];
        if (a != b) {
            return a < b ? -1 : 1;
        }
    }
    return left->length < right->length ? -1 : (left->length > right->length ? 1 : 0);
}

int64_t destrier_string_compare(String *left, String *right) {
    return string_order(left, right);
}

// The number of characters (Unicode code points), not bytes.
// How many of the 8 bytes of `word` start a UTF-8 character: those that are
// not continuation bytes (10xxxxxx).
static inline int64_t starts_in_word(uint64_t word) {
    uint64_t continuations = (word & ~(word << 1) & 0x8080808080808080ULL) >> 7;
    // One 0 or 1 per byte, summed into the top byte (no popcount
    // instruction is needed).
    return 8 - (int64_t)((continuations * 0x0101010101010101ULL) >> 56);
}

// How many bytes at the start of `bytes` are ASCII (below 0x80), looked at
// 32 bytes at a time: most text, and most of every request and body, is.
static inline int64_t ascii_run(const unsigned char *bytes, int64_t length) {
    int64_t index = 0;
    for (; index + 32 <= length; index += 32) {
        uint64_t a, b, c, d;
        memcpy(&a, bytes + index, 8);
        memcpy(&b, bytes + index + 8, 8);
        memcpy(&c, bytes + index + 16, 8);
        memcpy(&d, bytes + index + 24, 8);
        if (((a | b | c | d) & 0x8080808080808080ULL) != 0) {
            break;
        }
    }
    for (; index + 8 <= length; index += 8) {
        uint64_t word;
        memcpy(&word, bytes + index, 8);
        if ((word & 0x8080808080808080ULL) != 0) {
            break;
        }
    }
    while (index < length && bytes[index] < 0x80) {
        index++;
    }
    return index;
}

// The characters in UTF-8 text, 8 bytes at a time. Long text adds up its
// continuation bytes per byte lane in one word, 32 bytes a step, and sums
// the lanes every 248 words, before any lane can pass 255.
static int64_t utf8_characters(const char *bytes, int64_t length) {
    int64_t count = 0;
    int64_t index = 0;
    const uint64_t high = 0x8080808080808080ULL;
    const uint64_t lanes = 0x00FF00FF00FF00FFULL;
    while (index + 32 <= length) {
        int64_t words = (length - index) / 8;
        words = words > 248 ? 248 : words & ~(int64_t)3;
        uint64_t sums = 0;
        for (int64_t end = index + words * 8; index < end; index += 32) {
            uint64_t a, b, c, d;
            memcpy(&a, bytes + index, 8);
            memcpy(&b, bytes + index + 8, 8);
            memcpy(&c, bytes + index + 16, 8);
            memcpy(&d, bytes + index + 24, 8);
            sums += ((a & ~(a << 1) & high) >> 7) + ((b & ~(b << 1) & high) >> 7) +
                    ((c & ~(c << 1) & high) >> 7) + ((d & ~(d << 1) & high) >> 7);
        }
        uint64_t pairs = (sums & lanes) + ((sums >> 8) & lanes);
        int64_t continuations = (int64_t)((pairs * 0x0001000100010001ULL) >> 48);
        count += words * 8 - continuations;
    }
    for (; index + 8 <= length; index += 8) {
        uint64_t word;
        memcpy(&word, bytes + index, 8);
        count += starts_in_word(word);
    }
    // What is left, fewer than 8 bytes, read as one word with zeros above
    // (each counted as a character, and taken off again).
    int64_t left = length - index;
    if (left > 0) {
        const unsigned char *rest = (const unsigned char *)bytes + index;
        uint64_t word;
        if (left >= 4) {
            uint32_t low, high_part;
            memcpy(&low, rest, 4);
            memcpy(&high_part, rest + left - 4, 4);
            word = low | (uint64_t)high_part << (left - 4) * 8;
        } else {
            word = rest[0] | (uint64_t)rest[left / 2] << left / 2 * 8 |
                   (uint64_t)rest[left - 1] << (left - 1) * 8;
        }
        count += starts_in_word(word) - (8 - left);
    }
    return count;
}

// The bytes of a short text are read as the last ones of a block that starts
// before them, in the object's own header: no text is shorter than a branch
// foresees then, and lengths that vary (names, words) cost no wrong guesses.
_Static_assert(offsetof(String, bytes) >= 16, "sixteen bytes of a String come before its text");

int64_t destrier_string_length(String *string) {
    int64_t length = string->length;
#if defined(__SSE2__)
    if (length <= 16) {
        __m128i last = _mm_loadu_si128((const __m128i *)(string->bytes + length - 16));
        // The bytes that go on with a character are 0x80 to 0xBF, the lowest
        // there are as signed ones.
        unsigned going_on = (unsigned)_mm_movemask_epi8(_mm_cmplt_epi8(last, _mm_set1_epi8(-64)));
        going_on >>= 16 - length;
        return __builtin_expect(going_on == 0, 1) ? length : length - __builtin_popcount(going_on);
    }
#endif
    return utf8_characters(string->bytes, length);
}

// The fewest decimal digits that read back as a double (runtime/ryu.c,
// appended to this file).
static void ryu_shortest(double value, uint64_t *digits, int32_t *exponent);

// A whole number below 10^15 shows all its digits, then `.0`: 40.0, -0.0.
static void float_whole_text(double value, char *text) {
    uint64_t whole = (uint64_t)fabs(value);
    char digits[24];
    int count = 0;
    do {
        digits[count++] = (char)('0' + whole % 10);
        whole /= 10;
    } while (whole != 0);
    size_t length = 0;
    if (signbit(value)) {
        text[length++] = '-';
    }
    while (count > 0) {
        text[length++] = digits[--count];
    }
    memcpy(text + length, ".0", 3);
}

// The text `float_text` gives for a finite value that is not 0, from its
// fewest digits (Ryu): what `%.*g` gives with that many digits, a whole
// number below 10^17 with all its digits and `.0`.
static void float_text_shortest(double value, char *text) {
    uint64_t mantissa;
    int32_t exponent;
    ryu_shortest(value, &mantissa, &exponent);
    char digits[24];
    int count = 0;
    char backward[24];
    do {
        backward[count++] = (char)('0' + mantissa % 10);
        mantissa /= 10;
    } while (mantissa != 0);
    for (int index = 0; index < count; index++) {
        digits[index] = backward[count - 1 - index];
    }
    // The power of ten of the first digit.
    int leading = exponent + count - 1;
    size_t length = 0;
    if (value < 0) {
        text[length++] = '-';
    }
    if (leading >= count && leading < 17) {
        // Whole: every digit, then `.0`. From 2^53 on, doubles are whole
        // numbers and their exact digits are shown; below, the fewest
        // digits and zeros are those digits.
        double magnitude = fabs(value);
        if (magnitude >= 9007199254740992.0) {
            uint64_t whole = (uint64_t)magnitude;
            count = 0;
            do {
                backward[count++] = (char)('0' + whole % 10);
                whole /= 10;
            } while (whole != 0);
            while (count > 0) {
                text[length++] = backward[--count];
            }
        } else {
            memcpy(text + length, digits, (size_t)count);
            length += (size_t)count;
            for (int index = count; index <= leading; index++) {
                text[length++] = '0';
            }
        }
        memcpy(text + length, ".0", 3);
        return;
    }
    if (leading < -4 || leading >= count) {
        // d.ddde+XX, as %g writes it.
        text[length++] = digits[0];
        if (count > 1) {
            text[length++] = '.';
            memcpy(text + length, digits + 1, (size_t)count - 1);
            length += (size_t)count - 1;
        }
        text[length++] = 'e';
        text[length++] = leading < 0 ? '-' : '+';
        int power = leading < 0 ? -leading : leading;
        if (power >= 100) {
            text[length++] = (char)('0' + power / 100);
        }
        text[length++] = (char)('0' + power / 10 % 10);
        text[length++] = (char)('0' + power % 10);
        text[length] = '\0';
        return;
    }
    if (leading < 0) {
        text[length++] = '0';
        text[length++] = '.';
        for (int index = leading + 1; index < 0; index++) {
            text[length++] = '0';
        }
        memcpy(text + length, digits, (size_t)count);
        length += (size_t)count;
        text[length] = '\0';
        return;
    }
    memcpy(text + length, digits, (size_t)leading + 1);
    length += (size_t)leading + 1;
    text[length++] = '.';
    if (count > leading + 1) {
        memcpy(text + length, digits + leading + 1, (size_t)(count - leading - 1));
        length += (size_t)(count - leading - 1);
    } else {
        text[length++] = '0';
    }
    text[length] = '\0';
}

// Writes the shortest text that reads back as `value` into `text` (at least
// 64 bytes), as `to_string` shows it: always with a decimal point or an
// exponent so that it reads as a Float (3.0, 0.1, 1e+20); whole numbers
// below 10^17 with all their digits (40.0, not 4e+01).
static void float_text(double value, char *text) {
    if (value == floor(value) && fabs(value) < 1e15) {
        float_whole_text(value, text);
        return;
    }
    if (!isfinite(value)) {
        snprintf(text, 64, "%g", value);
        return;
    }
    float_text_shortest(value, text);
}

String *destrier_float_to_string(double value) {
    char text[64];
    float_text(value, text);
    return string_from_c(text);
}

// `value` rounded half away from zero to `decimals` digits after the point,
// written without trailing zeros (or a point when none are left).
static void float_short_digits(char *out, size_t room, double value, int decimals) {
    double scale = pow(10.0, decimals);
    double rounded = round(value * scale) / scale;
    snprintf(out, room, "%.*f", decimals, rounded);
    if (strchr(out, '.') != NULL) {
        size_t length = strlen(out);
        while (length > 0 && out[length - 1] == '0') {
            out[--length] = '\0';
        }
        if (length > 0 && out[length - 1] == '.') {
            out[--length] = '\0';
        }
    }
}

// Digits before the point of `value` (at least 1).
static int float_whole_digits(double value) {
    return value < 1.0 ? 1 : (int)floor(log10(value)) + 1;
}

// A number short enough to read at a glance (`to_short`): `digits`
// significant digits (3 by default, at least 1), trailing zeros dropped,
// and a suffix for each thousand: 1.23K, 45.6M, 7.1B, then T, Qa, Qi, Sx,
// Sp, Oc, No and Dc (10^33); past that, 1.23e36. Rounding that reaches the
// next thousand moves to its suffix (999,999 is "1M", never "1000K").
String *destrier_float_to_short(double value, int64_t digits) {
    if (isnan(value) || isinf(value)) {
        return destrier_float_to_string(value);
    }
    static const char *const suffixes[] = {"",   "K",  "M",  "B",  "T",  "Qa",
                                           "Qi", "Sx", "Sp", "Oc", "No", "Dc"};
    int wanted = digits < 1 ? 1 : digits > 17 ? 17 : (int)digits;
    const char *sign = value < 0 ? "-" : "";
    double size = fabs(value);
    char number[64], text[96];
    int group = size < 1000.0 ? 0 : (int)floor(log10(size) / 3.0);
    for (;;) {
        double part = size / pow(1000.0, group);
        int decimals = wanted - float_whole_digits(part);
        float_short_digits(number, sizeof number, part, decimals < 0 ? 0 : decimals);
        if (strtod(number, NULL) >= 1000.0 && group < 12) {
            group++;
            continue;
        }
        break;
    }
    if (group <= 11) {
        // "-0" is "0".
        if (strtod(number, NULL) == 0.0) {
            sign = "";
        }
        snprintf(text, sizeof text, "%s%s%s", sign, number, suffixes[group]);
        return string_from_c(text);
    }
    int exponent = (int)floor(log10(size));
    double mantissa = size / pow(10.0, exponent);
    float_short_digits(number, sizeof number, mantissa, wanted - 1);
    if (strtod(number, NULL) >= 10.0) {
        exponent++;
        float_short_digits(number, sizeof number, mantissa / 10.0, wanted - 1);
    }
    snprintf(text, sizeof text, "%s%se%d", sign, number, exponent);
    return string_from_c(text);
}

// The number with exactly `decimals` digits after the point (none for 0).
// It rounds the number's shortest decimal form (the digits `to_string`
// shows), half away from zero like `round`, so 2.5 gives "3" and 1.005 with
// two decimals gives "1.01". Never "-0.00". Infinity and NaN read as
// `to_string` gives them.
String *destrier_float_to_string_with(double value, int64_t decimals) {
    if (isnan(value) || isinf(value)) {
        return destrier_float_to_string(value);
    }
    if (decimals < 0) {
        decimals = 0;
    }
    if (decimals > 100) {
        decimals = 100;
    }
    // The shortest digits that read back as the same number: d.ddd e exponent.
    char text[64];
    for (int precision = 1; precision <= 17; precision++) {
        snprintf(text, sizeof text, "%.*e", precision - 1, value);
        if (strtod(text, NULL) == value) {
            break;
        }
    }
    bool negative = text[0] == '-';
    char digits[40];
    int64_t count = 0;
    const char *cursor = text + (negative ? 1 : 0);
    for (; *cursor != 'e'; cursor++) {
        if (*cursor >= '0' && *cursor <= '9') {
            digits[count++] = *cursor;
        }
    }
    int64_t exponent = strtol(cursor + 1, NULL, 10);
    // `digits` stand for 0.d1d2... times 10^(exponent + 1): `whole` of them
    // come before the point. Keep `whole + decimals` of them, rounded.
    int64_t whole = exponent + 1;
    int64_t keep = whole + decimals;
    // Room for a carry digit in front, then the kept digits.
    int64_t size = (keep > 0 ? keep : 0) + 1;
    char *kept = allocate_bytes((size_t)size);
    kept[0] = '0';
    for (int64_t index = 0; index < size - 1; index++) {
        kept[index + 1] = index < count ? digits[index] : '0';
    }
    if (keep >= 0 && keep < count && digits[keep] >= '5') {
        int64_t index = size - 1;
        while (kept[index] == '9') {
            kept[index] = '0';
            index--;
        }
        kept[index]++;
    }
    // Digits before the point: the carry slot and `whole` more of `kept`, or
    // just "0" when the number is below 0.1.
    int64_t integer_digits = whole >= 0 ? whole + 1 : 1;
    int64_t length = (negative ? 1 : 0) + integer_digits + (decimals > 0 ? 1 + decimals : 0);
    char *out = allocate_bytes((size_t)length + 1);
    int64_t written = 0;
    bool all_zero = true;
    if (negative) {
        out[written++] = '-';
    }
    int64_t start = written;
    for (int64_t index = 0; index < integer_digits; index++) {
        char digit = whole >= 0 ? kept[index] : '0';
        out[written++] = digit;
        all_zero = all_zero && digit == '0';
    }
    if (decimals > 0) {
        out[written++] = '.';
        for (int64_t index = 0; index < decimals; index++) {
            // Fraction digit `index` is digit `whole + index` (+1 for the
            // carry slot in front); before the carry slot it is a zero.
            int64_t position = whole + index + 1;
            char digit = position >= 0 && position < size ? kept[position] : '0';
            out[written++] = digit;
            all_zero = all_zero && digit == '0';
        }
    }
    out[written] = '\0';
    // Drop one leading zero of the integer part (the carry slot) when unused.
    char *shown = out + start;
    while (shown[0] == '0' && shown[1] >= '0' && shown[1] <= '9') {
        shown++;
    }
    if (negative && !all_zero) {
        shown--;
        shown[0] = '-';
    }
    String *result = string_from_c(shown);
    free(kept);
    free(out);
    return result;
}

String *destrier_bool_to_string(int64_t value) {
    return string_from_c(value ? "true" : "false");
}
