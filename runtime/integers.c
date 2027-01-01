// Integers of any size, and decimal numbers read from text.
// Part of the runtime of every program: see runtime.c.

// ----- Integers ---------------------------------------------------------------
//
// An `Int` never overflows: it grows as big as it needs to. Generated code
// keeps an `Int` in one 64-bit word. When the lowest bit is 1 the word holds
// a small integer in its upper 63 bits (`value * 2 + 1`); otherwise it is a
// pointer to a `BigInt` object, counted like any other object. A BigInt is
// always too big to be small, so every number has exactly one form, and two
// small words are equal exactly when their numbers are.
//
// Generated code does small arithmetic itself and calls these functions when
// an operand is big or a result does not fit. Arguments are borrowed;
// results are owned.

#define SMALL_MAX (((int64_t)1 << 62) - 1)
#define SMALL_MIN (-((int64_t)1 << 62))

typedef struct BigInt {
    Object header;
    int64_t negative;  // 1 for a negative number
    int64_t length;    // limbs in use; the last one is not zero
    uint32_t limbs[];  // magnitude, least significant first
} BigInt;

static inline bool is_small(int64_t word) {
    return (word & 1) != 0;
}

static inline int64_t small_value(int64_t word) {
    return word >> 1;
}

static inline int64_t small_word(int64_t value) {
    return (int64_t)(((uint64_t)value << 1) | 1);
}

static inline BigInt *big_of(int64_t word) {
    return (BigInt *)(intptr_t)word;
}

void destrier_int_retain(int64_t word) {
    if (!is_small(word) && word != 0) {
        destrier_retain(big_of(word));
    }
}

void destrier_int_release(int64_t word) {
    if (!is_small(word) && word != 0) {
        destrier_release(big_of(word));
    }
}

// The `retain` and `release` of an Int's type information: the runtime
// recognizes them, so that a list of Ints is dropped, copied or filtered
// with only a test of each word (most are small, and own nothing).
void destrier_retain_int_slot(void *slot) {
    destrier_int_retain(*(int64_t *)slot);
}

void destrier_release_int_slot(void *slot) {
    destrier_int_release(*(int64_t *)slot);
}

// A number as sign and magnitude, borrowed from a word. Small numbers use
// the two limbs of `storage`.
typedef struct Magnitude {
    bool negative;
    int64_t length;
    const uint32_t *limbs;
    uint32_t storage[2];
} Magnitude;

static void magnitude_of(int64_t word, Magnitude *out) {
    if (is_small(word)) {
        int64_t value = small_value(word);
        out->negative = value < 0;
        uint64_t size = value < 0 ? 0 - (uint64_t)value : (uint64_t)value;
        out->storage[0] = (uint32_t)size;
        out->storage[1] = (uint32_t)(size >> 32);
        out->length = size == 0 ? 0 : (size >> 32) == 0 ? 1 : 2;
        out->limbs = out->storage;
    } else {
        BigInt *big = big_of(word);
        out->negative = big->negative != 0;
        out->length = big->length;
        out->limbs = big->limbs;
    }
}

// Makes the word for a number, taking ownership of nothing: `limbs` is
// copied when the number is big.
static int64_t make_int(bool negative, const uint32_t *limbs, int64_t length) {
    while (length > 0 && limbs[length - 1] == 0) {
        length--;
    }
    if (length <= 2) {
        uint64_t size = length == 0 ? 0 : length == 1 ? limbs[0]
                                                      : ((uint64_t)limbs[1] << 32) | limbs[0];
        if (!negative && size <= (uint64_t)SMALL_MAX) {
            return small_word((int64_t)size);
        }
        if (negative && size <= (uint64_t)SMALL_MAX + 1) {
            return small_word((int64_t)(0 - size));
        }
    }
    BigInt *big = destrier_allocate((int64_t)(sizeof(BigInt) + (size_t)length * sizeof(uint32_t)),
                                  NULL);
    big->negative = negative ? 1 : 0;
    big->length = length;
    memcpy(big->limbs, limbs, (size_t)length * sizeof(uint32_t));
    return (int64_t)(intptr_t)big;
}

int64_t destrier_int_from_i64(int64_t value) {
    if (value >= SMALL_MIN && value <= SMALL_MAX) {
        return small_word(value);
    }
    uint64_t size = value < 0 ? 0 - (uint64_t)value : (uint64_t)value;
    uint32_t limbs[2] = {(uint32_t)size, (uint32_t)(size >> 32)};
    return make_int(value < 0, limbs, 2);
}

static int compare_magnitudes(const Magnitude *a, const Magnitude *b) {
    if (a->length != b->length) {
        return a->length < b->length ? -1 : 1;
    }
    for (int64_t index = a->length - 1; index >= 0; index--) {
        if (a->limbs[index] != b->limbs[index]) {
            return a->limbs[index] < b->limbs[index] ? -1 : 1;
        }
    }
    return 0;
}

// -1, 0 or 1.
int64_t destrier_int_compare(int64_t a, int64_t b) {
    if (is_small(a) && is_small(b)) {
        return a < b ? -1 : a > b ? 1 : 0;
    }
    Magnitude x, y;
    magnitude_of(a, &x);
    magnitude_of(b, &y);
    bool x_zero = x.length == 0, y_zero = y.length == 0;
    if (x.negative != y.negative && !(x_zero && y_zero)) {
        return x.negative ? -1 : 1;
    }
    int order = compare_magnitudes(&x, &y);
    return x.negative ? -order : order;
}

bool destrier_int_equal(int64_t a, int64_t b) {
    if (is_small(a) || is_small(b)) {
        return a == b;
    }
    return destrier_int_compare(a, b) == 0;
}

static uint32_t *scratch(int64_t length) {
    return allocate_bytes((size_t)(length > 0 ? length : 1) * sizeof(uint32_t));
}

// |a| + |b| into a buffer of max(length) + 1 limbs.
static int64_t add_magnitudes(const Magnitude *a, const Magnitude *b, uint32_t *out) {
    const Magnitude *longer = a->length >= b->length ? a : b;
    const Magnitude *shorter = longer == a ? b : a;
    uint64_t carry = 0;
    int64_t index = 0;
    for (; index < longer->length; index++) {
        uint64_t sum = (uint64_t)longer->limbs[index] + carry;
        if (index < shorter->length) {
            sum += shorter->limbs[index];
        }
        out[index] = (uint32_t)sum;
        carry = sum >> 32;
    }
    out[index] = (uint32_t)carry;
    return index + 1;
}

// |a| - |b| where |a| >= |b|.
static int64_t subtract_magnitudes(const Magnitude *a, const Magnitude *b, uint32_t *out) {
    int64_t borrow = 0;
    for (int64_t index = 0; index < a->length; index++) {
        int64_t difference = (int64_t)a->limbs[index] - borrow;
        if (index < b->length) {
            difference -= b->limbs[index];
        }
        borrow = difference < 0 ? 1 : 0;
        out[index] = (uint32_t)(difference + (borrow << 32));
    }
    return a->length;
}

static int64_t add_signed(const Magnitude *x, bool x_negative, const Magnitude *y,
                          bool y_negative) {
    int64_t size = (x->length > y->length ? x->length : y->length) + 1;
    uint32_t *out = scratch(size);
    int64_t result;
    if (x_negative == y_negative) {
        int64_t length = add_magnitudes(x, y, out);
        result = make_int(x_negative, out, length);
    } else if (compare_magnitudes(x, y) >= 0) {
        int64_t length = subtract_magnitudes(x, y, out);
        result = make_int(x_negative, out, length);
    } else {
        int64_t length = subtract_magnitudes(y, x, out);
        result = make_int(y_negative, out, length);
    }
    free(out);
    return result;
}

int64_t destrier_int_add(int64_t a, int64_t b) {
    if (is_small(a) && is_small(b)) {
        return destrier_int_from_i64(small_value(a) + small_value(b));
    }
    Magnitude x, y;
    magnitude_of(a, &x);
    magnitude_of(b, &y);
    return add_signed(&x, x.negative, &y, y.negative);
}

int64_t destrier_int_subtract(int64_t a, int64_t b) {
    if (is_small(a) && is_small(b)) {
        return destrier_int_from_i64(small_value(a) - small_value(b));
    }
    Magnitude x, y;
    magnitude_of(a, &x);
    magnitude_of(b, &y);
    return add_signed(&x, x.negative, &y, !y.negative);
}

int64_t destrier_int_negate(int64_t a) {
    if (is_small(a)) {
        return destrier_int_from_i64(-small_value(a));
    }
    BigInt *big = big_of(a);
    return make_int(big->negative == 0, big->limbs, big->length);
}

int64_t destrier_int_multiply(int64_t a, int64_t b) {
    Magnitude x, y;
    magnitude_of(a, &x);
    magnitude_of(b, &y);
    int64_t length = x.length + y.length;
    uint32_t *out = scratch(length);
    memset(out, 0, (size_t)(length > 0 ? length : 1) * sizeof(uint32_t));
    for (int64_t i = 0; i < x.length; i++) {
        uint64_t carry = 0;
        for (int64_t j = 0; j < y.length; j++) {
            uint64_t product = (uint64_t)x.limbs[i] * y.limbs[j] + out[i + j] + carry;
            out[i + j] = (uint32_t)product;
            carry = product >> 32;
        }
        out[i + y.length] = (uint32_t)carry;
    }
    int64_t result = make_int(x.negative != y.negative, out, length);
    free(out);
    return result;
}

static int leading_zeros(uint32_t value) {
    int count = 0;
    while ((value & 0x80000000u) == 0) {
        value <<= 1;
        count++;
    }
    return count;
}

// Divides magnitudes, truncating: quotient into `quotient` (u->length -
// v->length + 1 limbs), remainder into `remainder` (v->length limbs).
// Knuth's algorithm D, as written in Hacker's Delight (divmnu).
static void divide_magnitudes(const Magnitude *u, const Magnitude *v, uint32_t *quotient,
                              uint32_t *remainder) {
    int64_t m = u->length, n = v->length;
    if (m < n) {
        memcpy(remainder, u->limbs, (size_t)m * sizeof(uint32_t));
        memset(remainder + m, 0, (size_t)(n - m) * sizeof(uint32_t));
        quotient[0] = 0;
        return;
    }
    if (n == 1) {
        uint64_t rest = 0;
        for (int64_t j = m - 1; j >= 0; j--) {
            uint64_t current = (rest << 32) | u->limbs[j];
            quotient[j] = (uint32_t)(current / v->limbs[0]);
            rest = current % v->limbs[0];
        }
        remainder[0] = (uint32_t)rest;
        return;
    }
    const uint64_t base = (uint64_t)1 << 32;
    int shift = leading_zeros(v->limbs[n - 1]);
    uint32_t *vn = scratch(n);
    uint32_t *un = scratch(m + 1);
    for (int64_t i = n - 1; i > 0; i--) {
        vn[i] = (v->limbs[i] << shift) |
                (shift == 0 ? 0 : (uint32_t)((uint64_t)v->limbs[i - 1] >> (32 - shift)));
    }
    vn[0] = v->limbs[0] << shift;
    un[m] = shift == 0 ? 0 : (uint32_t)((uint64_t)u->limbs[m - 1] >> (32 - shift));
    for (int64_t i = m - 1; i > 0; i--) {
        un[i] = (u->limbs[i] << shift) |
                (shift == 0 ? 0 : (uint32_t)((uint64_t)u->limbs[i - 1] >> (32 - shift)));
    }
    un[0] = u->limbs[0] << shift;
    for (int64_t j = m - n; j >= 0; j--) {
        uint64_t top = ((uint64_t)un[j + n] << 32) | un[j + n - 1];
        uint64_t estimate = top / vn[n - 1];
        uint64_t rest = top % vn[n - 1];
        while (estimate >= base || estimate * vn[n - 2] > ((rest << 32) | un[j + n - 2])) {
            estimate--;
            rest += vn[n - 1];
            if (rest >= base) {
                break;
            }
        }
        int64_t borrow = 0;
        for (int64_t i = 0; i < n; i++) {
            uint64_t product = estimate * vn[i];
            int64_t difference = (int64_t)un[i + j] - borrow - (int64_t)(product & 0xFFFFFFFFu);
            un[i + j] = (uint32_t)difference;
            borrow = (int64_t)(product >> 32) - (difference >> 32);
        }
        int64_t difference = (int64_t)un[j + n] - borrow;
        un[j + n] = (uint32_t)difference;
        quotient[j] = (uint32_t)estimate;
        if (difference < 0) {
            quotient[j]--;
            uint64_t carry = 0;
            for (int64_t i = 0; i < n; i++) {
                uint64_t sum = (uint64_t)un[i + j] + vn[i] + carry;
                un[i + j] = (uint32_t)sum;
                carry = sum >> 32;
            }
            un[j + n] += (uint32_t)carry;
        }
    }
    for (int64_t i = 0; i < n; i++) {
        remainder[i] = (un[i] >> shift) |
                       (shift == 0 ? 0 : (uint32_t)((uint64_t)un[i + 1] << (32 - shift)));
    }
    free(vn);
    free(un);
}

// Truncating division and its remainder, whose sign follows `a` (as `/` and
// `%` on small numbers). `b` is not zero; generated code checks first.
static void int_divide(int64_t a, int64_t b, int64_t *quotient_out, int64_t *remainder_out) {
    Magnitude x, y;
    magnitude_of(a, &x);
    magnitude_of(b, &y);
    int64_t quotient_length = x.length >= y.length ? x.length - y.length + 1 : 1;
    uint32_t *quotient = scratch(quotient_length);
    uint32_t *remainder = scratch(y.length);
    memset(quotient, 0, (size_t)quotient_length * sizeof(uint32_t));
    divide_magnitudes(&x, &y, quotient, remainder);
    if (quotient_out != NULL) {
        *quotient_out = make_int(x.negative != y.negative, quotient, quotient_length);
    }
    if (remainder_out != NULL) {
        *remainder_out = make_int(x.negative, remainder, y.length);
    }
    free(quotient);
    free(remainder);
}

int64_t destrier_int_divide(int64_t a, int64_t b) {
    if (is_small(a) && is_small(b)) {
        return destrier_int_from_i64(small_value(a) / small_value(b));
    }
    int64_t quotient;
    int_divide(a, b, &quotient, NULL);
    return quotient;
}

int64_t destrier_int_remainder(int64_t a, int64_t b) {
    if (is_small(a) && is_small(b)) {
        return small_word(small_value(a) % small_value(b));
    }
    int64_t remainder;
    int_divide(a, b, NULL, &remainder);
    return remainder;
}

String *destrier_int_to_string(int64_t word) {
    if (is_small(word)) {
        // Digits written from the end, without printf.
        char text[24];
        char *end = text + sizeof text;
        char *cursor = end;
        int64_t value = small_value(word);
        uint64_t magnitude = value < 0 ? 0 - (uint64_t)value : (uint64_t)value;
        do {
            *--cursor = (char)('0' + magnitude % 10);
            magnitude /= 10;
        } while (magnitude != 0);
        if (value < 0) {
            *--cursor = '-';
        }
        return destrier_string_new(cursor, end - cursor);
    }
    // Peel off nine decimal digits at a time.
    BigInt *big = big_of(word);
    int64_t length = big->length;
    uint32_t *rest = scratch(length);
    memcpy(rest, big->limbs, (size_t)length * sizeof(uint32_t));
    size_t capacity = (size_t)length * 10 + 2;
    char *digits = allocate_bytes(capacity);
    size_t count = 0;
    while (length > 0) {
        uint64_t carry = 0;
        for (int64_t index = length - 1; index >= 0; index--) {
            uint64_t current = (carry << 32) | rest[index];
            rest[index] = (uint32_t)(current / 1000000000u);
            carry = current % 1000000000u;
        }
        while (length > 0 && rest[length - 1] == 0) {
            length--;
        }
        for (int digit = 0; digit < 9 && (length > 0 || carry > 0); digit++) {
            digits[count++] = (char)('0' + carry % 10);
            carry /= 10;
        }
    }
    if (big->negative) {
        digits[count++] = '-';
    }
    for (size_t i = 0; i < count / 2; i++) {
        char swap = digits[i];
        digits[i] = digits[count - 1 - i];
        digits[count - 1 - i] = swap;
    }
    String *text = destrier_string_new(digits, (int64_t)count);
    free(digits);
    free(rest);
    return text;
}

// The value of a digit in bases up to 36 (`a` and `A` are 10), or 99.
static int digit_value(char digit) {
    if (digit >= '0' && digit <= '9') {
        return digit - '0';
    }
    if (digit >= 'a' && digit <= 'z') {
        return digit - 'a' + 10;
    }
    if (digit >= 'A' && digit <= 'Z') {
        return digit - 'A' + 10;
    }
    return 99;
}

// Reads the digits of a number written in `base` (an optional sign, then
// digits) into an Int.
static bool int_from_digits_in(const char *text, int64_t length, int base, int64_t *out) {
    int64_t index = 0;
    bool negative = false;
    if (index < length && (text[index] == '-' || text[index] == '+')) {
        negative = text[index] == '-';
        index++;
    }
    if (index == length) {
        return false;
    }
    // A digit holds under 6 bits (base 36), and 9 decimal digits fit a limb.
    int64_t capacity = base == 10 ? (length - index) / 9 + 2 : (length - index) * 6 / 32 + 2;
    uint32_t *limbs = scratch(capacity);
    int64_t used = 0;
    for (; index < length; index++) {
        int digit = digit_value(text[index]);
        if (digit >= base) {
            free(limbs);
            return false;
        }
        uint64_t carry = (uint64_t)digit;
        for (int64_t limb = 0; limb < used; limb++) {
            uint64_t value = (uint64_t)limbs[limb] * (uint64_t)base + carry;
            limbs[limb] = (uint32_t)value;
            carry = value >> 32;
        }
        if (carry != 0) {
            limbs[used++] = (uint32_t)carry;
        }
    }
    *out = make_int(negative, limbs, used);
    free(limbs);
    return true;
}

// Reads decimal digits (an optional sign, then digits) into an Int.
static bool int_from_digits(const char *text, int64_t length, int64_t *out) {
    return int_from_digits_in(text, length, 10, out);
}

// An integer literal too big for 64 bits.
int64_t destrier_int_from_text(const char *text) {
    int64_t value = small_word(0);
    int_from_digits(text, (int64_t)strlen(text), &value);
    return value;
}

// Whole text only: an optional sign then digits, no spaces.
bool destrier_string_to_int(String *string, int64_t *out) {
    return int_from_digits(string->bytes, string->length, out);
}

static void check_base(const char *method, int64_t base) {
    if (base < 2 || base > 36) {
        char message[96];
        snprintf(message, sizeof message, "%s(%lld): a base is from 2 to 36", method,
                 (long long)base);
        destrier_panic_text(message);
    }
}

// `text.to_int(base)`: the whole text as a number written in `base` (2 to
// 36, letters in either case), an optional sign first.
bool destrier_string_to_int_in(String *string, int64_t base, int64_t *out) {
    check_base("to_int", base);
    return int_from_digits_in(string->bytes, string->length, (int)base, out);
}

// `number.to_string_in(base)`: the digits of the number in `base` (2 to
// 36), letters in lower case, `-` first for a negative number.
String *destrier_int_to_string_in(int64_t word, int64_t base) {
    check_base("to_string_in", base);
    Magnitude number;
    magnitude_of(word, &number);
    int64_t length = number.length;
    uint32_t *rest = scratch(length);
    memcpy(rest, number.limbs, (size_t)length * sizeof(uint32_t));
    // At most 32 digits a limb (base 2), a sign, and a lone zero.
    char *digits = allocate_bytes((size_t)length * 32 + 2);
    size_t count = 0;
    while (length > 0) {
        uint64_t carry = 0;
        for (int64_t index = length - 1; index >= 0; index--) {
            uint64_t current = (carry << 32) | rest[index];
            rest[index] = (uint32_t)(current / (uint64_t)base);
            carry = current % (uint64_t)base;
        }
        while (length > 0 && rest[length - 1] == 0) {
            length--;
        }
        digits[count++] = "0123456789abcdefghijklmnopqrstuvwxyz"[carry];
    }
    if (count == 0) {
        digits[count++] = '0';
    }
    if (number.negative) {
        digits[count++] = '-';
    }
    for (size_t i = 0; i < count / 2; i++) {
        char swap = digits[i];
        digits[i] = digits[count - 1 - i];
        digits[count - 1 - i] = swap;
    }
    String *text = destrier_string_new(digits, (int64_t)count);
    free(digits);
    free(rest);
    return text;
}

double destrier_int_to_float(int64_t word) {
    if (is_small(word)) {
        return (double)small_value(word);
    }
    BigInt *big = big_of(word);
    double value = 0;
    for (int64_t index = big->length - 1; index >= 0; index--) {
        value = value * 4294967296.0 + big->limbs[index];
    }
    return big->negative ? -value : value;
}

// Truncates toward zero. Infinity and NaN, which are no number, give 0.
int64_t destrier_float_to_int(double value) {
    if (value != value || value == INFINITY || value == -INFINITY) {
        return small_word(0);
    }
    value = trunc(value);
    if (value >= (double)SMALL_MIN && value <= (double)SMALL_MAX) {
        return small_word((int64_t)value);
    }
    bool negative = value < 0;
    double size = negative ? -value : value;
    int exponent;
    frexp(size, &exponent);
    int64_t length = exponent / 32 + 1;
    uint32_t *limbs = scratch(length);
    for (int64_t index = length - 1; index >= 0; index--) {
        double unit = ldexp(1.0, (int)(index * 32));
        double limb = floor(size / unit);
        limbs[index] = (uint32_t)limb;
        size -= limb * unit;
    }
    int64_t result = make_int(negative, limbs, length);
    free(limbs);
    return result;
}

// The text of a `FloatError`: the value is infinity or NaN.
String *destrier_float_error_text(double value) {
    const char *message = value != value  ? "NaN has no Int value"
                          : value > 0     ? "infinity has no Int value"
                                          : "negative infinity has no Int value";
    return destrier_string_new(message, (int64_t)strlen(message));
}

// The text of a `KeyError`, from the key's text.
String *destrier_key_error_text(String *key) {
    const char *prefix = "key not found: ";
    size_t prefix_length = strlen(prefix);
    String *text = destrier_allocate((int64_t)sizeof(String) + (int64_t)prefix_length + key->length + 1, NULL);
    text->length = (int64_t)prefix_length + key->length;
    memcpy(text->bytes, prefix, prefix_length);
    memcpy(text->bytes + prefix_length, key->bytes, (size_t)key->length);
    text->bytes[text->length] = '\0';
    return text;
}

// The text of an `IndexError`; both are Int words.
String *destrier_index_error_text(int64_t index, int64_t length) {
    String *index_text = destrier_int_to_string(index);
    String *length_text = destrier_int_to_string(length);
    size_t size = (size_t)(index_text->length + length_text->length) + 64;
    char *message = allocate_bytes(size);
    int written = snprintf(message, size, "index %s is out of bounds for a list of length %s",
                           index_text->bytes, length_text->bytes);
    String *text = destrier_string_new(message, written);
    free(message);
    destrier_release(index_text);
    destrier_release(length_text);
    return text;
}

// An Int that is an index or a count: -1 when it does not fit in 63 bits.
static int64_t int_as_count(int64_t word) {
    return is_small(word) ? small_value(word) : -1;
}

// ----- Reading decimal numbers -----

// Whether `text` starts with eight decimal digits, and their value (read
// eight at a time, as fast_float does).
static inline bool eight_digits(const char *text) {
    uint64_t value;
    memcpy(&value, text, 8);
    return ((value & UINT64_C(0xF0F0F0F0F0F0F0F0)) |
            (((value + UINT64_C(0x0606060606060606)) & UINT64_C(0xF0F0F0F0F0F0F0F0)) >> 4)) ==
           UINT64_C(0x3333333333333333);
}

static inline uint64_t eight_digits_value(const char *text) {
    uint64_t value;
    memcpy(&value, text, 8);
#if defined(__BYTE_ORDER__) && __BYTE_ORDER__ == __ORDER_BIG_ENDIAN__
    value = __builtin_bswap64(value);
#endif
    value -= UINT64_C(0x3030303030303030);
    value = value * 10 + (value >> 8);
    value = (((value & UINT64_C(0x000000FF000000FF)) * UINT64_C(0x000F424000000064)) +
             (((value >> 16) & UINT64_C(0x000000FF000000FF)) * UINT64_C(0x0000271000000001))) >>
            32;
    return value;
}

// Reads the digits at `*at` into `*mantissa` (at most 19 significant
// digits in all, counted by `*digits`); their count, or -1 past 19.
static inline int decimal_digits(const char *text, size_t length, size_t *at,
                                 uint64_t *mantissa, int *digits) {
    int count = 0;
    while (*at + 8 <= length && *digits + 8 <= 19 && eight_digits(text + *at)) {
        *mantissa = *mantissa * 100000000 + eight_digits_value(text + *at);
        *digits += 8;
        *at += 8;
        count += 8;
    }
    while (*at < length && text[*at] >= '0' && text[*at] <= '9') {
        if (*digits == 19) {
            return -1;
        }
        *mantissa = *mantissa * 10 + (uint64_t)(text[*at] - '0');
        (*digits)++;
        (*at)++;
        count++;
    }
    return count;
}

#ifdef __SIZEOF_INT128__
// `mantissa` (not 0) divided by 10^places, places from 1 to 19, rounded as
// `strtod` rounds. It is multiplied by 10^-places, known as its top 64 bits
// rounded down: the product's top 64 bits are short of the quotient's by
// less than 3, which decides the rounding unless they fall next to a half.
// False then.
static inline bool decimal_quotient(uint64_t mantissa, int places, double *out) {
    // tenths[k] = 10^-k * 2^(64 + lifts[k]), rounded down.
    static const uint64_t tenths[] = {
        0,
        0xCCCCCCCCCCCCCCCC, 0xA3D70A3D70A3D70A, 0x83126E978D4FDF3B, 0xD1B71758E219652B,
        0xA7C5AC471B478423, 0x8637BD05AF6C69B5, 0xD6BF94D5E57A42BC, 0xABCC77118461CEFC,
        0x89705F4136B4A597, 0xDBE6FECEBDEDD5BE, 0xAFEBFF0BCB24AAFE, 0x8CBCCC096F5088CB,
        0xE12E13424BB40E13, 0xB424DC35095CD80F, 0x901D7CF73AB0ACD9, 0xE69594BEC44DE15B,
        0xB877AA3236A4B449, 0x9392EE8E921D5D07, 0xEC1E4A7DB69561A5};
    static const uint8_t lifts[] = {0,  3,  6,  9,  13, 16, 19, 23, 26, 29,
                                    33, 36, 39, 43, 46, 49, 53, 56, 59, 63};
    int spare = __builtin_clzll(mantissa);
    unsigned __int128 product = (unsigned __int128)(mantissa << spare) * tenths[places];
    // In [2^126, 2^128), brought to [2^127, 2^128).
    int over = (product >> 127) != 0 ? 0 : 1;
    product <<= over;
    uint64_t top = (uint64_t)(product >> 64);
    uint64_t low = top & 0x7FF;
    if (low >= 0x3FE && low <= 0x400) {
        return false;
    }
    // top * 2^-(lift + spare + over), rounded to 53 bits.
    uint64_t kept = (top >> 11) + (low > 0x400);
    int power = 11 - (lifts[places] + spare + over);
    if (kept == (UINT64_C(1) << 53)) {
        kept >>= 1;
        power++;
    }
    uint64_t bits = ((uint64_t)(1023 + 52 + power) << 52) | (kept & ((UINT64_C(1) << 52) - 1));
    memcpy(out, &bits, sizeof *out);
    return true;
}
#endif

// A number at the start of a vector's text, read exactly as `strtod`
// reads it, faster for the plain decimals the runtime writes
// (`-0.22899999999999998`, `3`, `1.5e-7`):
// `[-]digits[.digits][e[+-]digits]`, at most 19 significant digits,
// written as a whole number below 2^64 or as one divided by 10^k,
// k <= 19. The quotient is worked out with 128-bit integers and rounded
// to nearest, ties to even, as `strtod` rounds. `*used`: the characters
// read. False when the text is not of that shape: the caller reads it
// with `strtod` then.
static bool vector_decimal(const char *text, size_t length, size_t *used, double *out) {
#ifdef __SIZEOF_INT128__
    static const uint64_t powers[] = {1,
                                      10,
                                      100,
                                      1000,
                                      10000,
                                      100000,
                                      1000000,
                                      10000000,
                                      100000000,
                                      1000000000,
                                      10000000000,
                                      100000000000,
                                      1000000000000,
                                      10000000000000,
                                      100000000000000,
                                      1000000000000000,
                                      10000000000000000,
                                      100000000000000000,
                                      1000000000000000000,
                                      10000000000000000000u};
    size_t at = 0;
    bool negative = false;
    if (at < length && (text[at] == '-' || text[at] == '+')) {
        negative = text[at] == '-';
        at++;
    }
    uint64_t mantissa = 0;
    int digits = 0;    // significant digits in `mantissa`
    int exponent = 0;  // of ten
    size_t start = at;
    while (at < length && text[at] == '0') {
        at++;
    }
    int whole = decimal_digits(text, length, &at, &mantissa, &digits);
    if (whole < 0) {
        return false;
    }
    bool any = at > start;
    if (at < length && text[at] == '.') {
        at++;
        size_t fraction = at;
        if (mantissa == 0) {
            while (at < length && text[at] == '0') {
                at++;
                exponent--;
            }
        }
        int count = decimal_digits(text, length, &at, &mantissa, &digits);
        if (count < 0) {
            return false;
        }
        exponent -= count;
        any = any || at > fraction;
    }
    if (!any) {
        return false;
    }
    if (at < length && (text[at] == 'e' || text[at] == 'E')) {
        at++;
        bool down = false;
        if (at < length && (text[at] == '-' || text[at] == '+')) {
            down = text[at] == '-';
            at++;
        }
        if (at >= length || text[at] < '0' || text[at] > '9') {
            return false;
        }
        int power = 0;
        while (at < length && text[at] >= '0' && text[at] <= '9') {
            if (power > 10000) {
                return false;
            }
            power = power * 10 + (text[at] - '0');
            at++;
        }
        exponent += down ? -power : power;
    }
    double value;
    if (mantissa == 0) {
        value = 0;
    } else if (exponent >= 0) {
        // A whole number: exact below 2^64, then rounded once by the
        // conversion.
        if (exponent > 19 || mantissa > UINT64_MAX / powers[exponent]) {
            return false;
        }
        value = (double)(mantissa * powers[exponent]);
    } else if (exponent >= -22 && mantissa <= (UINT64_C(1) << 53)) {
        // Both exact as doubles: one division, rounded as IEEE 754 rounds.
        static const double tens[] = {1e0,  1e1,  1e2,  1e3,  1e4,  1e5,  1e6,  1e7,
                                      1e8,  1e9,  1e10, 1e11, 1e12, 1e13, 1e14, 1e15,
                                      1e16, 1e17, 1e18, 1e19, 1e20, 1e21, 1e22};
        value = (double)mantissa / tens[-exponent];
    } else if (exponent >= -19) {
        // The division (128 bits wide, several times slower) settles those
        // that fall next to a half.
        if (decimal_quotient(mantissa, -exponent, &value)) {
            *out = negative ? -value : value;
            *used = at;
            return true;
        }
        uint64_t divisor = powers[-exponent];
        // The quotient (mantissa << shift) / divisor in [2^63, 2^64).
        int shift = 63 + (64 - __builtin_clzll(divisor)) - (64 - __builtin_clzll(mantissa));
        if (shift < 0) {
            shift = 0;
        }
        unsigned __int128 numerator = (unsigned __int128)mantissa << shift;
        unsigned __int128 quotient = numerator / divisor;
        while (quotient < ((unsigned __int128)1 << 63)) {
            shift++;
            numerator <<= 1;
            quotient = numerator / divisor;
        }
        while (quotient >= ((unsigned __int128)1 << 64)) {
            shift--;
            numerator >>= 1;
            quotient = numerator / divisor;
        }
        bool sticky = numerator - quotient * divisor != 0;
        uint64_t kept = (uint64_t)quotient >> 11;
        uint64_t rest = (uint64_t)quotient & 0x7FF;
        if (rest > 0x400 || (rest == 0x400 && (sticky || (kept & 1) != 0))) {
            kept++;
        }
        // kept * 2^(11 - shift), a normal number (at least 10^-19).
        int power = 11 - shift;
        if (kept == (UINT64_C(1) << 53)) {
            kept >>= 1;
            power++;
        }
        uint64_t bits =
            ((uint64_t)(1023 + 52 + power) << 52) | (kept & ((UINT64_C(1) << 52) - 1));
        memcpy(&value, &bits, sizeof value);
    } else {
        return false;
    }
    *out = negative ? -value : value;
    *used = at;
    return true;
#else
    (void)text;
    (void)length;
    (void)used;
    (void)out;
    return false;
#endif
}

// The number `length` characters write, which a zero ends.
static bool float_from_text(const char *text, size_t length, double *out) {
    if (length == 0 || text[0] == ' ' || text[0] == '\t' || text[0] == '\n') {
        return false;
    }
    // Plain decimals (`-0.22899999999999998`, `3`, `1.5e-7`) are read
    // without strtod, giving the same double; the rest with it.
    size_t used = 0;
    double value;
    if (vector_decimal(text, length, &used, &value) && used == length) {
        *out = value;
        return true;
    }
    char *end = NULL;
    errno = 0;
    value = strtod(text, &end);
    if (end != text + length || errno == ERANGE) {
        return false;
    }
    *out = value;
    return true;
}

bool destrier_string_to_float(String *string, double *out) {
    return float_from_text(string->bytes, (size_t)string->length, out);
}
