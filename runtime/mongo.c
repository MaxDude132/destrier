// MongoDB, spoken to over its wire protocol (OP_MSG and BSON), with no
// client library. Included from sql.c, whose connections, transactions of
// atomic groups and migrations it serves as one more driver.
//
// The compiler writes the same statements for MongoDB as for the SQL
// databases (src/sql/query.rs, rendered by the `mongo` backend): a small,
// fixed SQL that the running program also puts together (conditions
// chained with `filter`, lists, limits). This driver reads that SQL once
// per text (kept, as prepared statements are) and runs it as MongoDB
// commands: a select is an aggregation pipeline, with `$lookup` for joins
// and subqueries; an insert, update or delete is the matching command,
// with what SQL databases check themselves (references, defaults,
// conflicts) done here from the schema's description. Every statement
// outside an atomic group runs in a transaction of its own, so it is all
// or nothing as a SQL statement is.
//
// Other statements: a text starting with `{` is a MongoDB command written
// as JSON, whose `$1`, `$2`, ... are the parameters (`Shop.command(...)`,
// and the schema's creation and migrations); one starting with `#` lines
// is the schema's description (see `mongo_meta_parse`).

// ----- BSON ---------------------------------------------------------------------------

typedef struct Bson {
    Text text;
    size_t starts[64];
    int depth;
} Bson;

static void bson_bytes(Bson *bson, const void *bytes, size_t length) {
    text_add(&bson->text, (const char *)bytes, length);
}

static void bson_32(Bson *bson, int32_t value) {
    unsigned char bytes[4];
    uint32_t bits = (uint32_t)value;
    for (int index = 0; index < 4; index++) {
        bytes[index] = (unsigned char)(bits >> (8 * index));
    }
    bson_bytes(bson, bytes, 4);
}

static void bson_64(Bson *bson, int64_t value) {
    unsigned char bytes[8];
    uint64_t bits = (uint64_t)value;
    for (int index = 0; index < 8; index++) {
        bytes[index] = (unsigned char)(bits >> (8 * index));
    }
    bson_bytes(bson, bytes, 8);
}

// Starts a document (or an array) whose key was written.
static void bson_open(Bson *bson) {
    if (bson->depth == 64) {
        raise_panic(copy_text("a MongoDB command is nested too deeply"));
    }
    bson->starts[bson->depth++] = bson->text.length;
    bson_32(bson, 0);
}

static void bson_close(Bson *bson) {
    unsigned char zero = 0;
    bson_bytes(bson, &zero, 1);
    size_t start = bson->starts[--bson->depth];
    uint32_t length = (uint32_t)(bson->text.length - start);
    for (int index = 0; index < 4; index++) {
        bson->text.bytes[start + (size_t)index] = (char)(length >> (8 * index));
    }
}

static void bson_key(Bson *bson, unsigned char type, const char *key) {
    bson_bytes(bson, &type, 1);
    bson_bytes(bson, key, strlen(key) + 1);
}

static void bson_double(Bson *bson, const char *key, double value) {
    bson_key(bson, 0x01, key);
    uint64_t bits;
    memcpy(&bits, &value, 8);
    bson_64(bson, (int64_t)bits);
}

static void bson_string_n(Bson *bson, const char *key, const char *value, size_t length) {
    bson_key(bson, 0x02, key);
    bson_32(bson, (int32_t)length + 1);
    bson_bytes(bson, value, length);
    unsigned char zero = 0;
    bson_bytes(bson, &zero, 1);
}

static void bson_string(Bson *bson, const char *key, const char *value) {
    bson_string_n(bson, key, value, strlen(value));
}

static void bson_document(Bson *bson, const char *key) {
    bson_key(bson, 0x03, key);
    bson_open(bson);
}

static void bson_array(Bson *bson, const char *key) {
    bson_key(bson, 0x04, key);
    bson_open(bson);
}

static void bson_binary(Bson *bson, const char *key, unsigned char subtype,
                        const unsigned char *bytes, size_t length) {
    bson_key(bson, 0x05, key);
    bson_32(bson, (int32_t)length);
    bson_bytes(bson, &subtype, 1);
    bson_bytes(bson, bytes, length);
}

static void bson_bool(Bson *bson, const char *key, bool value) {
    bson_key(bson, 0x08, key);
    unsigned char byte = value ? 1 : 0;
    bson_bytes(bson, &byte, 1);
}

static void bson_null(Bson *bson, const char *key) {
    bson_key(bson, 0x0A, key);
}

static void bson_int32(Bson *bson, const char *key, int32_t value) {
    bson_key(bson, 0x10, key);
    bson_32(bson, value);
}

static void bson_int64(Bson *bson, const char *key, int64_t value) {
    bson_key(bson, 0x12, key);
    bson_64(bson, value);
}

// A value read from another document, with its type.
static void bson_value(Bson *bson, const char *key, unsigned char type,
                       const unsigned char *value, size_t length) {
    bson_key(bson, type, key);
    bson_bytes(bson, value, length);
}

// The key of an array's item.
static const char *bson_index(int index, char out[16]) {
    snprintf(out, 16, "%d", index);
    return out;
}

static void bson_free(Bson *bson) {
    free(bson->text.bytes);
    memset(bson, 0, sizeof(Bson));
}

static uint32_t bson_read_32(const unsigned char *bytes) {
    return (uint32_t)bytes[0] | (uint32_t)bytes[1] << 8 | (uint32_t)bytes[2] << 16 |
           (uint32_t)bytes[3] << 24;
}

static uint64_t bson_read_64(const unsigned char *bytes) {
    return (uint64_t)bson_read_32(bytes) | (uint64_t)bson_read_32(bytes + 4) << 32;
}

// Walks a document's elements.
typedef struct BsonIter {
    const unsigned char *at;
    const unsigned char *end;
    unsigned char type;
    const char *key;
    const unsigned char *value;
    size_t length;
} BsonIter;

static void bson_iter_start(BsonIter *iter, const unsigned char *document) {
    uint32_t length = bson_read_32(document);
    iter->at = document + 4;
    iter->end = document + length - 1;
}

// The length of a value of `type` at `value`, or 0 when unknown.
static size_t bson_value_length(unsigned char type, const unsigned char *value,
                                const unsigned char *end) {
    size_t room = (size_t)(end - value);
    switch (type) {
    case 0x01:
    case 0x09:
    case 0x11:
    case 0x12:
        return 8;
    case 0x02:
    case 0x0D:
    case 0x0E:
        return room >= 4 ? 4 + bson_read_32(value) : 0;
    case 0x03:
    case 0x04:
        return room >= 4 ? bson_read_32(value) : 0;
    case 0x05:
        return room >= 4 ? 5 + bson_read_32(value) : 0;
    case 0x07:
        return 12;
    case 0x08:
        return 1;
    case 0x0A:
    case 0x06:
    case 0xFF:
    case 0x7F:
        return 0;
    case 0x10:
        return 4;
    case 0x13:
        return 16;
    case 0x0B: {
        size_t first = strnlen((const char *)value, room);
        size_t second = strnlen((const char *)value + first + 1, room - first - 1);
        return first + second + 2;
    }
    default:
        return (size_t)-1;
    }
}

static bool bson_next(BsonIter *iter) {
    if (iter->at >= iter->end) {
        return false;
    }
    iter->type = *iter->at++;
    iter->key = (const char *)iter->at;
    size_t key_length = strnlen(iter->key, (size_t)(iter->end - iter->at));
    iter->at += key_length + 1;
    iter->value = iter->at;
    iter->length = bson_value_length(iter->type, iter->value, iter->end + 1);
    if (iter->length == (size_t)-1 || iter->value + iter->length > iter->end) {
        iter->at = iter->end;
        return false;
    }
    iter->at += iter->length;
    return true;
}

static bool bson_find(const unsigned char *document, const char *key, BsonIter *found) {
    bson_iter_start(found, document);
    while (bson_next(found)) {
        if (strcmp(found->key, key) == 0) {
            return true;
        }
    }
    return false;
}

static bool bson_number(const BsonIter *iter, double *out) {
    switch (iter->type) {
    case 0x01: {
        uint64_t bits = bson_read_64(iter->value);
        memcpy(out, &bits, 8);
        return true;
    }
    case 0x10:
        *out = (int32_t)bson_read_32(iter->value);
        return true;
    case 0x12:
        *out = (double)(int64_t)bson_read_64(iter->value);
        return true;
    case 0x08:
        *out = iter->value[0];
        return true;
    default:
        return false;
    }
}

static int64_t bson_integer(const BsonIter *iter) {
    if (iter->type == 0x10) {
        return (int32_t)bson_read_32(iter->value);
    }
    if (iter->type == 0x12) {
        return (int64_t)bson_read_64(iter->value);
    }
    double number = 0;
    bson_number(iter, &number);
    return (int64_t)number;
}

static const char *bson_text(const BsonIter *iter) {
    return iter->type == 0x02 ? (const char *)iter->value + 4 : NULL;
}

// ----- JSON, both ways ------------------------------------------------------------------

static void mjson_string(Text *out, const char *text, size_t length) {
    text_add_c(out, "\"");
    for (size_t index = 0; index < length; index++) {
        unsigned char byte = (unsigned char)text[index];
        char escaped[8];
        if (byte == '"' || byte == '\\') {
            escaped[0] = '\\';
            escaped[1] = (char)byte;
            text_add(out, escaped, 2);
        } else if (byte < 0x20) {
            snprintf(escaped, sizeof escaped, "\\u%04x", byte);
            text_add_c(out, escaped);
        } else {
            text_add(out, (const char *)&byte, 1);
        }
    }
    text_add_c(out, "\"");
}

static void mjson_number(Text *out, double number) {
    char digits[64];
    if (number == (double)(int64_t)number && number > -1e15 && number < 1e15) {
        snprintf(digits, sizeof digits, "%" PRId64 ".0", (int64_t)number);
    } else {
        // The shortest text that reads back the same, as `to_string` finds
        // it (runtime.c).
        float_text(number, digits);
    }
    text_add_c(out, digits);
}

static void bson_json_value(Text *out, unsigned char type, const unsigned char *value,
                            size_t length);

static void bson_json(Text *out, const unsigned char *document, bool array) {
    text_add_c(out, array ? "[" : "{");
    BsonIter iter;
    bson_iter_start(&iter, document);
    bool first = true;
    while (bson_next(&iter)) {
        if (!first) {
            text_add_c(out, ",");
        }
        first = false;
        if (!array) {
            mjson_string(out, iter.key, strlen(iter.key));
            text_add_c(out, ":");
        }
        bson_json_value(out, iter.type, iter.value, iter.length);
    }
    text_add_c(out, array ? "]" : "}");
}

static void bson_json_value(Text *out, unsigned char type, const unsigned char *value,
                            size_t length) {
    char digits[48];
    BsonIter iter = {.type = type, .value = value, .length = length};
    switch (type) {
    case 0x01: {
        double number = 0;
        bson_number(&iter, &number);
        mjson_number(out, number);
        break;
    }
    case 0x02:
        mjson_string(out, (const char *)value + 4, bson_read_32(value) - 1);
        break;
    case 0x03:
    case 0x04:
        bson_json(out, value, type == 0x04);
        break;
    case 0x05: {
        char *encoded = base64_encode(value + 5, bson_read_32(value));
        snprintf(digits, sizeof digits, "\"%02x\"}}", value[4]);
        text_add_c(out, "{\"$binary\":{\"base64\":\"");
        text_add_c(out, encoded);
        text_add_c(out, "\",\"subType\":");
        text_add_c(out, digits);
        free(encoded);
        break;
    }
    case 0x07:
        text_add_c(out, "{\"$oid\":\"");
        hex_digest(value, 12, digits);
        text_add_c(out, digits);
        text_add_c(out, "\"}");
        break;
    case 0x08:
        text_add_c(out, value[0] ? "true" : "false");
        break;
    case 0x09:
        snprintf(digits, sizeof digits, "{\"$date\":%" PRId64 "}", (int64_t)bson_read_64(value));
        text_add_c(out, digits);
        break;
    case 0x10:
    case 0x12:
        snprintf(digits, sizeof digits, "%" PRId64, bson_integer(&iter));
        text_add_c(out, digits);
        break;
    case 0x11:
        snprintf(digits, sizeof digits, "{\"$timestamp\":%" PRIu64 "}", bson_read_64(value));
        text_add_c(out, digits);
        break;
    default:
        text_add_c(out, "null");
    }
}

// A value of the program, as the runtime gives it (a tag letter and the
// value), as BSON: Int as int64, Float as double, Bool, none as null; text,
// dates, instants and UUIDs as strings (fixed-width, so they order as their
// values do); a vector as an array of doubles.
static void bson_parameter(Bson *bson, const char *key, const String *value) {
    const char *text = value->bytes + 1;
    switch (value->length > 0 ? value->bytes[0] : 'n') {
    case 'i':
        bson_int64(bson, key, strtoll(text, NULL, 10));
        break;
    case 'r':
        bson_double(bson, key, strtod(text, NULL));
        break;
    case 'b':
        bson_bool(bson, key, text[0] == '1');
        break;
    case 'n':
        bson_null(bson, key);
        break;
    case 'v': {
        bson_array(bson, key);
        const char *cursor = text;
        while (*cursor == '[' || *cursor == ' ') {
            cursor++;
        }
        int index = 0;
        while (*cursor != '\0' && *cursor != ']') {
            char *end = NULL;
            double number = strtod(cursor, &end);
            if (end == cursor) {
                break;
            }
            char item[16];
            bson_double(bson, bson_index(index++, item), number);
            cursor = end;
            while (*cursor == ',' || *cursor == ' ') {
                cursor++;
            }
        }
        bson_close(bson);
        break;
    }
    default:
        bson_string_n(bson, key, text, (size_t)value->length - 1);
    }
}

static String *mongo_parameter(List *parameters, int64_t number) {
    if (parameters == NULL || number < 1 || number > parameters->length) {
        return NULL;
    }
    String *value;
    memcpy(&value, parameters->data + (size_t)(number - 1) * sizeof(String *),
           sizeof(String *));
    return value;
}

typedef struct MjsonReader {
    const char *at;
    List *parameters;
    char *failure;
} MjsonReader;

static void mjson_space(MjsonReader *reader) {
    while (*reader->at == ' ' || *reader->at == '\n' || *reader->at == '\t' ||
           *reader->at == '\r') {
        reader->at++;
    }
}

static bool mjson_fail(MjsonReader *reader, const char *what) {
    if (reader->failure == NULL) {
        reader->failure = text_format("the MongoDB command is not valid JSON: %s near `%.20s`",
                                      what, reader->at);
    }
    return false;
}

// A JSON string's text, unescaped.
static bool mjson_read_string(MjsonReader *reader, Text *out) {
    if (*reader->at != '"') {
        return mjson_fail(reader, "a string was expected");
    }
    reader->at++;
    while (*reader->at != '"') {
        if (*reader->at == '\0') {
            return mjson_fail(reader, "a string is not closed");
        }
        if (*reader->at != '\\') {
            text_add(out, reader->at++, 1);
            continue;
        }
        reader->at++;
        char escaped = *reader->at++;
        switch (escaped) {
        case 'n':
            text_add_c(out, "\n");
            break;
        case 't':
            text_add_c(out, "\t");
            break;
        case 'r':
            text_add_c(out, "\r");
            break;
        case 'b':
            text_add_c(out, "\b");
            break;
        case 'f':
            text_add_c(out, "\f");
            break;
        case 'u': {
            unsigned code = 0;
            for (int index = 0; index < 4; index++) {
                char digit = *reader->at++;
                code = code * 16 + (unsigned)(isdigit((unsigned char)digit) ? digit - '0'
                                                : (tolower((unsigned char)digit) - 'a' + 10));
            }
            if (code >= 0xD800 && code < 0xDC00 && reader->at[0] == '\\' &&
                reader->at[1] == 'u') {
                unsigned low = 0;
                reader->at += 2;
                for (int index = 0; index < 4; index++) {
                    char digit = *reader->at++;
                    low = low * 16 + (unsigned)(isdigit((unsigned char)digit)
                                                    ? digit - '0'
                                                    : (tolower((unsigned char)digit) - 'a' + 10));
                }
                code = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
            }
            char bytes[4];
            size_t length;
            if (code < 0x80) {
                bytes[0] = (char)code;
                length = 1;
            } else if (code < 0x800) {
                bytes[0] = (char)(0xC0 | code >> 6);
                bytes[1] = (char)(0x80 | (code & 0x3F));
                length = 2;
            } else if (code < 0x10000) {
                bytes[0] = (char)(0xE0 | code >> 12);
                bytes[1] = (char)(0x80 | (code >> 6 & 0x3F));
                bytes[2] = (char)(0x80 | (code & 0x3F));
                length = 3;
            } else {
                bytes[0] = (char)(0xF0 | code >> 18);
                bytes[1] = (char)(0x80 | (code >> 12 & 0x3F));
                bytes[2] = (char)(0x80 | (code >> 6 & 0x3F));
                bytes[3] = (char)(0x80 | (code & 0x3F));
                length = 4;
            }
            text_add(out, bytes, length);
            break;
        }
        default:
            text_add(out, &escaped, 1);
        }
    }
    reader->at++;
    return true;
}

static bool mjson_read_value(MjsonReader *reader, Bson *bson, const char *key);

static bool mjson_read_container(MjsonReader *reader, Bson *bson, bool array) {
    reader->at++;
    mjson_space(reader);
    char close = array ? ']' : '}';
    int index = 0;
    while (*reader->at != close) {
        Text key = {0};
        char item[16];
        if (array) {
            text_add_c(&key, bson_index(index, item));
        } else {
            if (!mjson_read_string(reader, &key)) {
                free(key.bytes);
                return false;
            }
            mjson_space(reader);
            if (*reader->at != ':') {
                free(key.bytes);
                return mjson_fail(reader, "`:` was expected");
            }
            reader->at++;
        }
        mjson_space(reader);
        bool read = mjson_read_value(reader, bson, key.bytes != NULL ? key.bytes : "");
        free(key.bytes);
        if (!read) {
            return false;
        }
        index++;
        mjson_space(reader);
        if (*reader->at == ',') {
            reader->at++;
            mjson_space(reader);
        } else if (*reader->at != close) {
            return mjson_fail(reader, "`,` was expected");
        }
    }
    reader->at++;
    return true;
}

static bool mjson_read_value(MjsonReader *reader, Bson *bson, const char *key) {
    char first = *reader->at;
    if (first == '{') {
        bson_document(bson, key);
        bool read = mjson_read_container(reader, bson, false);
        bson_close(bson);
        return read;
    }
    if (first == '[') {
        bson_array(bson, key);
        bool read = mjson_read_container(reader, bson, true);
        bson_close(bson);
        return read;
    }
    if (first == '"') {
        Text text = {0};
        bool read = mjson_read_string(reader, &text);
        bson_string_n(bson, key, text.bytes != NULL ? text.bytes : "", text.length);
        free(text.bytes);
        return read;
    }
    if (first == '$' && isdigit((unsigned char)reader->at[1])) {
        char *end = NULL;
        long number = strtol(reader->at + 1, &end, 10);
        reader->at = end;
        String *value = mongo_parameter(reader->parameters, number);
        if (value == NULL) {
            return mjson_fail(reader, "no value is given for this parameter");
        }
        bson_parameter(bson, key, value);
        return true;
    }
    if (strncmp(reader->at, "true", 4) == 0) {
        reader->at += 4;
        bson_bool(bson, key, true);
        return true;
    }
    if (strncmp(reader->at, "false", 5) == 0) {
        reader->at += 5;
        bson_bool(bson, key, false);
        return true;
    }
    if (strncmp(reader->at, "null", 4) == 0) {
        reader->at += 4;
        bson_null(bson, key);
        return true;
    }
    if (first == '-' || isdigit((unsigned char)first)) {
        const char *start = reader->at;
        bool whole = true;
        reader->at++;
        while (isdigit((unsigned char)*reader->at) || *reader->at == '.' ||
               *reader->at == 'e' || *reader->at == 'E' || *reader->at == '+' ||
               *reader->at == '-') {
            if (!isdigit((unsigned char)*reader->at)) {
                whole = false;
            }
            reader->at++;
        }
        if (whole) {
            long long number = strtoll(start, NULL, 10);
            if (number >= INT32_MIN && number <= INT32_MAX) {
                bson_int32(bson, key, (int32_t)number);
            } else {
                bson_int64(bson, key, number);
            }
        } else {
            bson_double(bson, key, strtod(start, NULL));
        }
        return true;
    }
    return mjson_fail(reader, "a value was expected");
}

// A JSON object as a BSON document, `$n` standing for the parameters.
static char *mjson_to_bson(const char *json, List *parameters, Bson *bson) {
    MjsonReader reader = {json, parameters, NULL};
    mjson_space(&reader);
    if (*reader.at != '{') {
        return copy_text("a MongoDB command is a JSON object");
    }
    bson_open(bson);
    bool read = mjson_read_container(&reader, bson, false);
    bson_close(bson);
    mjson_space(&reader);
    if (read && *reader.at != '\0') {
        mjson_fail(&reader, "the command goes on after its end");
    }
    return reader.failure;
}

// ----- The connection --------------------------------------------------------------------

typedef struct MongoMeta MongoMeta;

typedef struct Mongo {
    int socket;
    DestrierTls *tls;
    char *database;
    char *host;
    int32_t request;
    unsigned char *received;
    size_t received_capacity;
    // The session its transactions belong to.
    unsigned char session[16];
    int64_t transaction_number;
    // In a transaction: whether its first command was sent, which starts
    // it; whether it failed (MongoDB aborts a transaction on any error, and
    // has no savepoints to go back to).
    bool in_transaction;
    bool started;
    char *poisoned;
    // Holding the lock that makes an atomic block running again run alone.
    bool alone;
    // Listed in `destrier_running` (see `mongo_enter`).
    bool entered;
    bool broken;
    Database *owner;
    // When the transaction began (milliseconds), for saying why MongoDB
    // aborted one that ran past its time limit.
    int64_t transaction_began;
    // Inserts of the transaction not sent yet (see `mongo_hold`).
    struct MongoPending *pending;
    size_t pending_count;
    // References the transaction knows exist (see `check_references`).
    struct MongoKnown *known;
    // Ids taken from `destrier_counters` and not used yet (see `next_id`).
    struct MongoIds *ids;
    size_t ids_count;
    // `mongo_writes` when the transaction began (see `mongo_vector_search`).
    int64_t writes_at_begin;
    // Reading from a secondary (see `mongo_read_begin`): the URL's
    // `read_from`, the connection to a secondary (made when first needed),
    // whether a block that only reads is running on it, and the time of the
    // snapshot its reads share once the first read gave it.
    int read_from;
    struct Mongo *reader;
    bool reading;
    bool snapshot_known;
    unsigned char snapshot_time[8];
    // When no secondary answered (milliseconds), so that blocks do not each
    // look for one again: the next look is 30 seconds later.
    int64_t reader_missed_at;
} Mongo;

// Inserts of one collection held back in a transaction, sent together.
typedef struct MongoPending {
    char *collection;
    // The documents, one after the other.
    Text documents;
    size_t count;
} MongoPending;

// A set of `collection` + value texts, in open addressing.
typedef struct MongoKnown {
    char **slots;
    size_t capacity;
    size_t count;
} MongoKnown;

// A block of ids of one table taken from its counter: `next` to `last`
// are this connection's; `size` is how many the next block takes.
typedef struct MongoIds {
    char *table;
    int64_t next;
    int64_t last;
    int64_t size;
    // Taken in the transaction running: given back at its end when unused.
    bool taken;
} MongoIds;

typedef struct MongoAddress {
    char *user;
    char *password;
    char *hosts;
    char *name;
    char *auth_source;
    bool tls;
    bool tls_insecure;
    char *tls_ca;
    // `readPreference`: 0 the primary (the default and `primaryPreferred`),
    // 1 a secondary only (`secondary`), 2 a secondary when one answers
    // (`secondaryPreferred`, `nearest`). Only blocks that read nothing but
    // reads go to a secondary (see `mongo_read_begin`).
    int read_from;
} MongoAddress;

static void mongo_address_free(MongoAddress *address) {
    free(address->user);
    free(address->password);
    free(address->hosts);
    free(address->name);
    free(address->auth_source);
    free(address->tls_ca);
}

static bool mongo_true(const char *value) {
    return strcmp(value, "true") == 0 || strcmp(value, "1") == 0 || strcmp(value, "yes") == 0;
}

// ----- mongodb+srv:// ---------------------------------------------------------------------
//
// A `mongodb+srv://name.example.com/db` URL names a DNS name, not servers:
// its SRV records (_mongodb._tcp.name.example.com) give the servers, each a
// host and port, and its TXT record may add options (authSource,
// replicaSet). TLS is on unless the URL says tls=false. Each server must be
// in the name's own domain (what follows its first dot), so that a DNS
// answer cannot send the program elsewhere. The answer is kept for a minute.

#if defined(DESTRIER_WINDOWS)
#include <windns.h>
#elif !defined(DESTRIER_ANDROID) && !defined(DESTRIER_WEB)
// Declared here rather than taken from <resolv.h>: its <arpa/nameser.h>
// defines short names (S_UPDATE, QUERY...) that clash with this file's own.
#if defined(__APPLE__)
int res_9_query(const char *name, int class, int type, unsigned char *answer, int length);
#define srv_res_query res_9_query
#elif defined(__GLIBC__) && __GLIBC__ == 2 && __GLIBC_MINOR__ < 34
int __res_query(const char *name, int class, int type, unsigned char *answer, int length);
#define srv_res_query __res_query
#else
int res_query(const char *name, int class, int type, unsigned char *answer, int length);
#define srv_res_query res_query
#endif
#endif

#if !defined(DESTRIER_ANDROID) && !defined(DESTRIER_WEB)
// A DNS name at `at` of an answer (compressed names followed), into `out`;
// the position after it, or 0 when the answer is broken.
static size_t srv_dns_name(const unsigned char *answer, size_t length, size_t at, Text *out) {
    size_t after = 0;
    int jumps = 0;
    while (at < length) {
        unsigned char size = answer[at];
        if (size == 0) {
            return after != 0 ? after : at + 1;
        }
        if ((size & 0xC0) == 0xC0) {
            if (at + 1 >= length || ++jumps > 16) {
                return 0;
            }
            if (after == 0) {
                after = at + 2;
            }
            at = ((size_t)(size & 0x3F) << 8) | answer[at + 1];
            continue;
        }
        if (at + 1 + size > length) {
            return 0;
        }
        if (out->length > 0) {
            text_add(out, ".", 1);
        }
        text_add(out, (const char *)answer + at + 1, size);
        at += 1 + (size_t)size;
    }
    return 0;
}

// Whether `host` ends with `domain` after a dot.
static bool srv_in_domain(const char *host, const char *domain) {
    size_t host_length = strlen(host);
    size_t domain_length = strlen(domain);
    while (host_length > 0 && host[host_length - 1] == '.') {
        host_length--;
    }
    return host_length > domain_length + 1 &&
           strncasecmp(host + host_length - domain_length, domain, domain_length) == 0 &&
           host[host_length - domain_length - 1] == '.';
}
#endif

// The servers ("host:port,host:port") and the TXT options of `name`, or
// why not.
static char *srv_lookup(const char *name, char **hosts, char **options) {
    *hosts = NULL;
    *options = NULL;
    const char *dot = strchr(name, '.');
    if (dot == NULL || strchr(dot + 1, '.') == NULL) {
        return text_format("mongodb+srv://%s: the name needs at least three parts "
                           "(cluster0.example.com)", name);
    }
    const char *domain = dot + 1;
#if defined(DESTRIER_ANDROID) || defined(DESTRIER_WEB)
    // No DNS resolver to ask for SRV records here.
    (void)domain;
    return text_format("mongodb+srv:// URLs are not supported here: give the servers' "
                       "addresses with mongodb://host1,host2/name?tls=true");
#else
#if defined(DESTRIER_WINDOWS)
    char *query = text_format("_mongodb._tcp.%s", name);
    PDNS_RECORD records = NULL;
    DNS_STATUS status = DnsQuery_A(query, DNS_TYPE_SRV, DNS_QUERY_STANDARD, NULL, &records, NULL);
    free(query);
    if (status != 0 || records == NULL) {
        return text_format("mongodb+srv://%s: no SRV records found (_mongodb._tcp.%s)", name, name);
    }
    Text found = {0};
    char *failure = NULL;
    for (PDNS_RECORD record = records; record != NULL; record = record->pNext) {
        if (record->wType != DNS_TYPE_SRV) {
            continue;
        }
        const char *target = record->Data.SRV.pNameTarget;
        if (!srv_in_domain(target, domain) && failure == NULL) {
            failure = text_format("mongodb+srv://%s: the server %s is not in %s", name, target,
                                  domain);
        }
        char *entry = text_format("%s%s:%u", found.length > 0 ? "," : "", target,
                                  (unsigned)record->Data.SRV.wPort);
        text_add_c(&found, entry);
        free(entry);
    }
    DnsRecordListFree(records, DnsFreeRecordList);
    query = text_format("%s", name);
    records = NULL;
    if (DnsQuery_A(query, DNS_TYPE_TEXT, DNS_QUERY_STANDARD, NULL, &records, NULL) == 0) {
        Text text = {0};
        for (PDNS_RECORD record = records; record != NULL; record = record->pNext) {
            if (record->wType == DNS_TYPE_TEXT) {
                for (DWORD i = 0; i < record->Data.TXT.dwStringCount; i++) {
                    text_add_c(&text, record->Data.TXT.pStringArray[i]);
                }
            }
        }
        DnsRecordListFree(records, DnsFreeRecordList);
        *options = text.bytes;
    }
    free(query);
#else
    unsigned char answer[8192];
    char *query = text_format("_mongodb._tcp.%s", name);
    int length = srv_res_query(query, 1 /* IN */, 33 /* SRV */, answer, sizeof answer);
    free(query);
    if (length < 12) {
        return text_format("mongodb+srv://%s: no SRV records found (_mongodb._tcp.%s)", name, name);
    }
    Text found = {0};
    char *failure = NULL;
    size_t at = 12;
    int questions = (answer[4] << 8) | answer[5];
    int answers = (answer[6] << 8) | answer[7];
    for (int i = 0; i < questions && at != 0; i++) {
        Text skipped = {0};
        at = srv_dns_name(answer, (size_t)length, at, &skipped);
        free(skipped.bytes);
        at = at != 0 ? at + 4 : 0;
    }
    for (int i = 0; i < answers && at != 0 && at < (size_t)length; i++) {
        Text owner = {0};
        at = srv_dns_name(answer, (size_t)length, at, &owner);
        free(owner.bytes);
        if (at == 0 || at + 10 > (size_t)length) {
            break;
        }
        int type = (answer[at] << 8) | answer[at + 1];
        size_t data_length = ((size_t)answer[at + 8] << 8) | answer[at + 9];
        size_t data = at + 10;
        at = data + data_length;
        if (type != 33 || data_length < 7 || at > (size_t)length) {
            continue;
        }
        unsigned port = ((unsigned)answer[data + 4] << 8) | answer[data + 5];
        Text target = {0};
        if (srv_dns_name(answer, (size_t)length, data + 6, &target) == 0 || target.bytes == NULL) {
            free(target.bytes);
            continue;
        }
        if (!srv_in_domain(target.bytes, domain) && failure == NULL) {
            failure = text_format("mongodb+srv://%s: the server %s is not in %s", name,
                                  target.bytes, domain);
        }
        char *entry = text_format("%s%s:%u", found.length > 0 ? "," : "", target.bytes, port);
        text_add_c(&found, entry);
        free(entry);
        free(target.bytes);
    }
    // The TXT record: options joined as one text.
    length = srv_res_query(name, 1, 16 /* TXT */, answer, sizeof answer);
    if (length >= 12) {
        Text text = {0};
        size_t place = 12;
        int asked = (answer[4] << 8) | answer[5];
        int given = (answer[6] << 8) | answer[7];
        for (int i = 0; i < asked && place != 0; i++) {
            Text skipped = {0};
            place = srv_dns_name(answer, (size_t)length, place, &skipped);
            free(skipped.bytes);
            place = place != 0 ? place + 4 : 0;
        }
        for (int i = 0; i < given && place != 0 && place + 10 <= (size_t)length; i++) {
            Text owner = {0};
            place = srv_dns_name(answer, (size_t)length, place, &owner);
            free(owner.bytes);
            if (place == 0 || place + 10 > (size_t)length) {
                break;
            }
            int type = (answer[place] << 8) | answer[place + 1];
            size_t data_length = ((size_t)answer[place + 8] << 8) | answer[place + 9];
            size_t data = place + 10;
            place = data + data_length;
            if (type != 16 || place > (size_t)length) {
                continue;
            }
            for (size_t piece = data; piece < data + data_length;) {
                size_t size = answer[piece];
                if (piece + 1 + size > data + data_length) {
                    break;
                }
                text_add(&text, (const char *)answer + piece + 1, size);
                piece += 1 + size;
            }
        }
        *options = text.bytes;
    }
#endif
    if (found.bytes == NULL) {
        free(failure);
        free(*options);
        *options = NULL;
        return text_format("mongodb+srv://%s: no SRV records found (_mongodb._tcp.%s)", name, name);
    }
    if (failure != NULL) {
        free(found.bytes);
        free(*options);
        *options = NULL;
        return failure;
    }
    *hosts = found.bytes;
    return NULL;
#endif
}

// The servers and options of `name`, looked up at most once a minute.
typedef struct SrvKept {
    char *name;
    char *hosts;
    char *options;
    int64_t at;
    struct SrvKept *next;
} SrvKept;

static pthread_mutex_t srv_lock = PTHREAD_MUTEX_INITIALIZER;
static SrvKept *srv_kept = NULL;

static int64_t milliseconds_now(void);

static char *srv_servers(const char *name, char **hosts, char **options) {
    int64_t now = milliseconds_now();
    pthread_mutex_lock(&srv_lock);
    for (SrvKept *kept = srv_kept; kept != NULL; kept = kept->next) {
        if (strcmp(kept->name, name) == 0 && now - kept->at < 60000) {
            *hosts = copy_text(kept->hosts);
            *options = kept->options != NULL ? copy_text(kept->options) : NULL;
            pthread_mutex_unlock(&srv_lock);
            return NULL;
        }
    }
    pthread_mutex_unlock(&srv_lock);
    char *failure = srv_lookup(name, hosts, options);
    if (failure != NULL) {
        return failure;
    }
    SrvKept *kept = allocate_bytes(sizeof(SrvKept));
    kept->name = copy_text(name);
    kept->hosts = copy_text(*hosts);
    kept->options = *options != NULL ? copy_text(*options) : NULL;
    kept->at = now;
    pthread_mutex_lock(&srv_lock);
    kept->next = srv_kept;
    srv_kept = kept;
    pthread_mutex_unlock(&srv_lock);
    return NULL;
}

// The options of a URL (`key=value&key=value`) into `address`.
static void mongo_options_apply(const char *cursor, MongoAddress *address) {
    while (*cursor != '\0') {
        size_t length = strcspn(cursor, "&");
        const char *equals = memchr(cursor, '=', length);
        if (equals != NULL) {
            size_t key_length = (size_t)(equals - cursor);
            char *value = percent_decoded(equals + 1, length - key_length - 1);
            if (my_key_is(cursor, key_length, "authSource")) {
                address_set(&address->auth_source, value);
            } else if (my_key_is(cursor, key_length, "tls") ||
                       my_key_is(cursor, key_length, "ssl")) {
                address->tls = mongo_true(value);
                free(value);
            } else if (my_key_is(cursor, key_length, "tlsCAFile")) {
                address_set(&address->tls_ca, value);
                address->tls = true;
            } else if (my_key_is(cursor, key_length, "readPreference")) {
                address->read_from = strcmp(value, "secondary") == 0            ? 1
                                     : strcmp(value, "secondaryPreferred") == 0 ? 2
                                     : strcmp(value, "nearest") == 0            ? 2
                                                                                : 0;
                free(value);
            } else if (my_key_is(cursor, key_length, "tlsInsecure") ||
                       my_key_is(cursor, key_length, "tlsAllowInvalidCertificates")) {
                address->tls_insecure = mongo_true(value);
                free(value);
            } else {
                free(value);  // replicaSet, timeouts and the like
            }
        }
        cursor += length;
        if (*cursor == '&') {
            cursor++;
        }
    }
}

// `mongodb://user:password@host:27017,host2:27017/name?authSource=admin&tls=true`,
// or `mongodb+srv://user:password@cluster.example.com/name`.
static char *mongo_address_parse(const char *url, MongoAddress *address) {
    memset(address, 0, sizeof(MongoAddress));
    bool srv = strncmp(url, "mongodb+srv://", 14) == 0;
    if (!srv && strncmp(url, "mongodb://", 10) != 0) {
        return text_format("the URL %s does not start with mongodb:// or mongodb+srv://", url);
    }
    const char *cursor = url + (srv ? 14 : 10);
    const char *end = cursor + strcspn(cursor, "/?");
    const char *at = NULL;
    for (const char *scan = cursor; scan < end; scan++) {
        if (*scan == '@') {
            at = scan;
        }
    }
    if (at != NULL) {
        const char *colon = memchr(cursor, ':', (size_t)(at - cursor));
        if (colon != NULL) {
            address->user = percent_decoded(cursor, (size_t)(colon - cursor));
            address->password = percent_decoded(colon + 1, (size_t)(at - colon - 1));
        } else {
            address->user = percent_decoded(cursor, (size_t)(at - cursor));
        }
        cursor = at + 1;
    }
    address->hosts = percent_decoded(cursor, (size_t)(end - cursor));
    if (srv) {
        if (address->hosts[0] == '\0' || strchr(address->hosts, ',') != NULL ||
            strchr(address->hosts, ':') != NULL) {
            return text_format("the URL %s gives one name and no port after mongodb+srv:// "
                               "(the servers come from its DNS records)",
                               url);
        }
        char *servers = NULL;
        char *options = NULL;
        char *failure = srv_servers(address->hosts, &servers, &options);
        if (failure != NULL) {
            return failure;
        }
        address_set(&address->hosts, servers);
        address->tls = true;
        if (options != NULL) {
            mongo_options_apply(options, address);  // the URL's own options win
            free(options);
        }
    } else if (address->hosts[0] == '\0') {
        address_set(&address->hosts, copy_text("127.0.0.1"));
    }
    cursor = end;
    if (*cursor == '/') {
        cursor++;
        size_t length = strcspn(cursor, "?");
        if (length > 0) {
            address->name = percent_decoded(cursor, length);
        }
        cursor += length;
    }
    if (*cursor == '?') {
        mongo_options_apply(cursor + 1, address);
    }
    if (address->name == NULL) {
        return text_format("the URL %s names no database: mongodb://host/name", url);
    }
    if (address->auth_source == NULL) {
        address->auth_source = copy_text(address->user != NULL ? "admin" : address->name);
    }
    return NULL;
}

static bool mongo_send(Mongo *mongo, const unsigned char *bytes, size_t length) {
    if (mongo->tls != NULL) {
        return destrier_tls_send(mongo->tls, bytes, length) == 0;
    }
    while (length > 0) {
        ssize_t sent = send(mongo->socket, bytes, length, MSG_NOSIGNAL);
        if (sent < 0 && errno == EINTR) {
            continue;
        }
        if (sent <= 0) {
            return false;
        }
        bytes += sent;
        length -= (size_t)sent;
    }
    return true;
}

static bool mongo_read(Mongo *mongo, unsigned char *bytes, size_t length) {
    while (length > 0) {
        long got;
        if (mongo->tls != NULL) {
            got = destrier_tls_receive(mongo->tls, bytes, length);
        } else {
            got = recv(mongo->socket, bytes, length, 0);
            if (got < 0 && errno == EINTR) {
                continue;
            }
        }
        if (got <= 0) {
            return false;
        }
        bytes += got;
        length -= (size_t)got;
    }
    return true;
}

// Sends a command (a whole BSON document, `$db` included) and reads the
// reply's document into `mongo->received`.
static char *mongo_round_trip(Mongo *mongo, const Bson *command, const unsigned char **reply) {
    size_t length = 16 + 4 + 1 + command->text.length;
    unsigned char header[21];
    int32_t request = ++mongo->request;
    uint32_t fields[4] = {(uint32_t)length, (uint32_t)request, 0, 2013};
    for (int field = 0; field < 4; field++) {
        for (int index = 0; index < 4; index++) {
            header[field * 4 + index] = (unsigned char)(fields[field] >> (8 * index));
        }
    }
    memset(header + 16, 0, 5);  // no flags; section kind 0
    unsigned char *message = allocate_bytes(length);
    memcpy(message, header, 21);
    memcpy(message + 21, command->text.bytes, command->text.length);
    bool sent = mongo_send(mongo, message, length);
    free(message);
    if (!sent) {
        return copy_text("the connection to MongoDB broke");
    }
    unsigned char head[16];
    if (!mongo_read(mongo, head, 16)) {
        return copy_text("the connection to MongoDB broke");
    }
    uint32_t total = bson_read_32(head);
    if (total < 21 || total > 64 * 1024 * 1024 || bson_read_32(head + 12) != 2013) {
        return copy_text("MongoDB answered with a message this program does not read");
    }
    if (mongo->received_capacity < total) {
        mongo->received = realloc(mongo->received, total);
        if (mongo->received == NULL) {
            out_of_memory();
        }
        mongo->received_capacity = total;
    }
    if (!mongo_read(mongo, mongo->received, total - 16)) {
        return copy_text("the connection to MongoDB broke");
    }
    // Flags, then the body section.
    if (mongo->received[4] != 0) {
        return copy_text("MongoDB answered with a message this program does not read");
    }
    *reply = mongo->received + 5;
    return NULL;
}

// The error of a reply, or NULL when it succeeded. Write errors count too.
// A transaction that met another sets `*transient`.
static char *mongo_reply_error(const unsigned char *reply, bool *transient, int *code_out) {
    BsonIter found;
    double ok = 0;
    if (bson_find(reply, "errorLabels", &found) && found.type == 0x04) {
        BsonIter label;
        bson_iter_start(&label, found.value);
        while (bson_next(&label)) {
            const char *text = bson_text(&label);
            if (text != NULL && strcmp(text, "TransientTransactionError") == 0) {
                *transient = true;
            }
        }
    }
    if (bson_find(reply, "ok", &found)) {
        bson_number(&found, &ok);
    }
    int code = 0;
    const char *message = NULL;
    if (ok != 1) {
        if (bson_find(reply, "code", &found)) {
            code = (int)bson_integer(&found);
        }
        if (bson_find(reply, "errmsg", &found)) {
            message = bson_text(&found);
        }
    } else if (bson_find(reply, "writeErrors", &found) && found.type == 0x04) {
        BsonIter first;
        bson_iter_start(&first, found.value);
        if (bson_next(&first) && first.type == 0x03) {
            BsonIter field;
            if (bson_find(first.value, "code", &field)) {
                code = (int)bson_integer(&field);
            }
            if (bson_find(first.value, "errmsg", &field)) {
                message = bson_text(&field);
            }
        }
        if (message == NULL) {
            message = "a write failed";
        }
    } else if (bson_find(reply, "writeConcernError", &found) && found.type == 0x03) {
        BsonIter field;
        message = bson_find(found.value, "errmsg", &field) ? bson_text(&field) : NULL;
        if (message == NULL) {
            message = "the write was not acknowledged";
        }
    } else {
        return NULL;
    }
    if (code == 112 || code == 251 || code == 24) {
        // WriteConflict, NoSuchTransaction, LockTimeout.
        *transient = *transient || code == 112;
    }
    if (code_out != NULL) {
        *code_out = code;
    }
    return text_format("%s (error %d)", message != NULL ? message : "the command failed", code);
}

// The session fields of a command in the transaction.
static void mongo_session_fields(Mongo *mongo, Bson *bson) {
    bson_document(bson, "lsid");
    bson_binary(bson, "id", 4, mongo->session, 16);
    bson_close(bson);
}

static bool mongo_transaction_fields(Mongo *mongo, Bson *bson) {
    mongo_session_fields(mongo, bson);
    if (!mongo->in_transaction) {
        return false;
    }
    bson_int64(bson, "txnNumber", mongo->transaction_number);
    if (!mongo->started) {
        bson_bool(bson, "startTransaction", true);
        bson_document(bson, "readConcern");
        bson_string(bson, "level", "snapshot");
        bson_close(bson);
    }
    bson_bool(bson, "autocommit", false);
    return true;
}

// Runs a command given as a document still open (its own fields written):
// adds the transaction's fields and `$db`, closes it, sends it. The reply
// stays in the connection until the next command.
static int64_t milliseconds_now(void);

static char *mongo_read_run(Mongo *mongo, Bson *command, const char *database,
                            const unsigned char **reply, int *code);

static char *mongo_run_on(Mongo *mongo, Bson *command, const char *database,
                          const unsigned char **reply, int *code, bool transactional) {
    if (transactional && mongo->reading && mongo->reader != NULL) {
        return mongo_read_run(mongo, command, database, reply, code);
    }
    if (transactional && mongo->in_transaction && mongo->poisoned != NULL) {
        bson_free(command);
        return copy_text(mongo->poisoned);
    }
    // Every command of a statement is in the connection's session (a
    // cursor's next rows too), and in its transaction when one is open.
    bool in = transactional && mongo_transaction_fields(mongo, command);
    bson_string(command, "$db", database);
    bson_close(command);
    static int logging = -1;
    if (logging < 0) {
        logging = getenv("DESTRIER_MONGO_LOG") != NULL;
    }
    if (logging) {
        // Each command as MongoDB is sent it, for finding what a
        // statement became.
        Text shown = {0};
        bson_json(&shown, (const unsigned char *)command->text.bytes, false);
        fprintf(stderr, "mongo: %s\n", shown.bytes != NULL ? shown.bytes : "");
        if (getenv("DESTRIER_MONGO_HEX") != NULL) {
            for (size_t at = 0; at < command->text.length; at++) {
                unsigned char byte = (unsigned char)command->text.bytes[at];
                fprintf(stderr, byte >= 32 && byte < 127 ? "%c" : "\\x%02x", byte);
            }
            fprintf(stderr, "\n");
        }
        free(shown.bytes);
    }
    char *failure = mongo_round_trip(mongo, command, reply);
    bson_free(command);
    if (failure != NULL) {
        mongo->broken = true;
        return failure;
    }
    if (in) {
        mongo->started = true;
    }
    bool transient = false;
    int error_code = 0;
    failure = mongo_reply_error(*reply, &transient, &error_code);
    if (code != NULL) {
        *code = error_code;
    }
    if (failure != NULL && in && error_code == 251 &&
        milliseconds_now() - mongo->transaction_began >= 55000) {
        char *explained = text_format(
            "MongoDB ended the transaction, which ran longer than it lets one run "
            "(transactionLifetimeLimitSeconds, 60 seconds unless the server is set otherwise): %s",
            failure);
        free(failure);
        failure = explained;
    }
    if (failure != NULL && in) {
        // MongoDB aborted the transaction: nothing more runs in it.
        mongo->poisoned = text_format("an earlier statement of the transaction failed: %s",
                                      failure);
        if (transient && current_group != NULL) {
            atomic_conflict = true;
        }
    }
    return failure;
}

static char *mongo_run(Mongo *mongo, Bson *command, const unsigned char **reply, int *code,
                       bool transactional) {
    return mongo_run_on(mongo, command, mongo->database, reply, code, transactional);
}

// ----- Signing in and connecting ----------------------------------------------------------

// A SCRAM user name: `=` and `,` escaped.
static char *scram_name(const char *user) {
    Text out = {0};
    for (const char *cursor = user; *cursor != '\0'; cursor++) {
        if (*cursor == '=') {
            text_add_c(&out, "=3D");
        } else if (*cursor == ',') {
            text_add_c(&out, "=2C");
        } else {
            text_add(&out, cursor, 1);
        }
    }
    return out.bytes != NULL ? out.bytes : copy_text("");
}

// The binary `payload` of a SASL reply, as text.
static char *sasl_payload(const unsigned char *reply, int32_t *conversation, bool *done) {
    BsonIter found;
    if (bson_find(reply, "conversationId", &found)) {
        *conversation = (int32_t)bson_integer(&found);
    }
    *done = bson_find(reply, "done", &found) && found.type == 0x08 && found.value[0] != 0;
    if (!bson_find(reply, "payload", &found) || found.type != 0x05) {
        return NULL;
    }
    uint32_t length = bson_read_32(found.value);
    char *text = allocate_bytes(length + 1);
    memcpy(text, found.value + 5, length);
    text[length] = '\0';
    return text;
}

// SCRAM-SHA-256 with `saslStart` and `saslContinue`.
static char *mongo_sign_in(Mongo *mongo, MongoAddress *address) {
    unsigned char random[18];
    if (destrier_random_bytes(random, sizeof random) != 0) {
        return copy_text("cannot make random bytes for signing in");
    }
    char *client_nonce = base64_encode(random, sizeof random);
    char *name = scram_name(address->user);
    char *first_bare = text_format("n=%s,r=%s", name, client_nonce);
    free(name);
    char *first = text_format("n,,%s", first_bare);
    char *failure = NULL;
    char *server_first = NULL;
    char *server_nonce = NULL;
    char *salt_text = NULL;
    char *iterations_text = NULL;
    char *final_bare = NULL;
    char *auth = NULL;
    char *server_final = NULL;
    const unsigned char *reply = NULL;
    int32_t conversation = 0;
    bool done = false;
    unsigned char salted[32];
    Bson start = {0};
    bson_open(&start);
    bson_int32(&start, "saslStart", 1);
    bson_string(&start, "mechanism", "SCRAM-SHA-256");
    bson_binary(&start, "payload", 0, (const unsigned char *)first, strlen(first));
    bson_int32(&start, "autoAuthorize", 1);
    bson_document(&start, "options");
    bson_bool(&start, "skipEmptyExchange", true);
    bson_close(&start);
    failure = mongo_run_on(mongo, &start, address->auth_source, &reply, NULL, false);
    if (failure != NULL) {
        goto done;
    }
    server_first = sasl_payload(reply, &conversation, &done);
    if (server_first == NULL) {
        failure = copy_text("unexpected answer from MongoDB while signing in");
        goto done;
    }
    size_t server_first_length = strlen(server_first);
    server_nonce = scram_field(server_first, server_first_length, 'r');
    salt_text = scram_field(server_first, server_first_length, 's');
    iterations_text = scram_field(server_first, server_first_length, 'i');
    if (server_nonce == NULL || salt_text == NULL || iterations_text == NULL ||
        strncmp(server_nonce, client_nonce, strlen(client_nonce)) != 0) {
        failure = copy_text("the server's sign-in answer is not valid SCRAM");
        goto done;
    }
    unsigned char salt[256];
    long salt_length = base64_decode(salt_text, strlen(salt_text), salt, sizeof salt);
    long iterations = strtol(iterations_text, NULL, 10);
    const char *password = address->password != NULL ? address->password : "";
    if (salt_length <= 0 || iterations <= 0) {
        failure = copy_text("the server's sign-in answer is not valid SCRAM");
        goto done;
    }
    if (destrier_pbkdf2_sha256((const unsigned char *)password, strlen(password), salt,
                               (size_t)salt_length, (unsigned)iterations, salted) != 0) {
        failure = copy_text("cannot hash the password");
        goto done;
    }
    unsigned char client_key[32];
    unsigned char stored_key[32];
    unsigned char signature[32];
    unsigned char proof[32];
    destrier_hmac_sha256(salted, 32, (const unsigned char *)"Client Key", 10, client_key);
    destrier_sha256(client_key, 32, stored_key);
    final_bare = text_format("c=biws,r=%s", server_nonce);
    auth = text_format("%s,%s,%s", first_bare, server_first, final_bare);
    destrier_hmac_sha256(stored_key, 32, (const unsigned char *)auth, strlen(auth), signature);
    for (int index = 0; index < 32; index++) {
        proof[index] = client_key[index] ^ signature[index];
    }
    char *proof_text = base64_encode(proof, 32);
    char *final = text_format("%s,p=%s", final_bare, proof_text);
    free(proof_text);
    Bson next = {0};
    bson_open(&next);
    bson_int32(&next, "saslContinue", 1);
    bson_int32(&next, "conversationId", conversation);
    bson_binary(&next, "payload", 0, (const unsigned char *)final, strlen(final));
    free(final);
    failure = mongo_run_on(mongo, &next, address->auth_source, &reply, NULL, false);
    if (failure != NULL) {
        goto done;
    }
    server_final = sasl_payload(reply, &conversation, &done);
    // The server proves it knows the password too.
    unsigned char server_key[32];
    unsigned char expected[32];
    destrier_hmac_sha256(salted, 32, (const unsigned char *)"Server Key", 10, server_key);
    destrier_hmac_sha256(server_key, 32, (const unsigned char *)auth, strlen(auth), expected);
    char *verifier =
        server_final != NULL ? scram_field(server_final, strlen(server_final), 'v') : NULL;
    unsigned char given[64];
    long given_length =
        verifier != NULL ? base64_decode(verifier, strlen(verifier), given, sizeof given) : -1;
    free(verifier);
    if (given_length != 32 || memcmp(given, expected, 32) != 0) {
        failure = copy_text("the server could not prove that it knows the password");
        goto done;
    }
    while (!done) {
        // Servers that do not skip the empty last step.
        Bson empty = {0};
        bson_open(&empty);
        bson_int32(&empty, "saslContinue", 1);
        bson_int32(&empty, "conversationId", conversation);
        bson_binary(&empty, "payload", 0, (const unsigned char *)"", 0);
        failure = mongo_run_on(mongo, &empty, address->auth_source, &reply, NULL, false);
        if (failure != NULL) {
            goto done;
        }
        free(sasl_payload(reply, &conversation, &done));
    }
done:
    free(client_nonce);
    free(first_bare);
    free(first);
    free(server_first);
    free(server_nonce);
    free(salt_text);
    free(iterations_text);
    free(final_bare);
    free(auth);
    free(server_final);
    return failure;
}

static void mongo_close(Mongo *mongo) {
    if (mongo->reader != NULL) {
        mongo_close(mongo->reader);
    }
    destrier_tls_end(mongo->tls);
    if (mongo->socket >= 0) {
        socket_close(mongo->socket);
    }
    free(mongo->received);
    free(mongo->database);
    free(mongo->host);
    free(mongo->poisoned);
    for (size_t index = 0; index < mongo->pending_count; index++) {
        free(mongo->pending[index].collection);
        free(mongo->pending[index].documents.bytes);
    }
    free(mongo->pending);
    if (mongo->known != NULL) {
        for (size_t index = 0; index < mongo->known->capacity; index++) {
            free(mongo->known->slots[index]);
        }
        free(mongo->known->slots);
        free(mongo->known);
    }
    for (size_t index = 0; index < mongo->ids_count; index++) {
        free(mongo->ids[index].table);
    }
    free(mongo->ids);
    free(mongo);
}

// Connects to one server of the URL (`host` or `host:port`) and asks it
// what it is.
static char *mongo_open(Mongo *mongo, MongoAddress *address, const char *server,
                        const unsigned char **hello) {
    MyAddress place;
    memset(&place, 0, sizeof place);
    const char *colon = strrchr(server, ':');
    bool bracketed = server[0] == '[';
    if (bracketed) {
        const char *close = strchr(server, ']');
        place.host = copy_text("");
        if (close != NULL) {
            free(place.host);
            place.host = allocate_bytes((size_t)(close - server));
            memcpy(place.host, server + 1, (size_t)(close - server - 1));
            place.host[close - server - 1] = '\0';
            colon = close[1] == ':' ? close + 1 : NULL;
        }
    } else if (colon != NULL) {
        place.host = allocate_bytes((size_t)(colon - server) + 1);
        memcpy(place.host, server, (size_t)(colon - server));
        place.host[colon - server] = '\0';
    } else {
        place.host = copy_text(server);
    }
    place.port = copy_text(colon != NULL ? colon + 1 : "27017");
    char *failure = NULL;
    mongo->socket = my_socket_connect(&place, &failure);
    if (mongo->socket >= 0 && address->tls) {
        mongo->tls = destrier_tls_start(mongo->socket, place.host, address->tls_insecure ? 0 : 2,
                                        address->tls_ca, &failure);
        if (mongo->tls == NULL && failure == NULL) {
            failure = copy_text("cannot start TLS with MongoDB");
        }
    }
    free(mongo->host);
    mongo->host = text_format("%s:%s", place.host, place.port);
    my_address_free(&place);
    if (failure != NULL) {
        return failure;
    }
    Bson command = {0};
    bson_open(&command);
    bson_int32(&command, "hello", 1);
    bson_bool(&command, "helloOk", true);
    bson_document(&command, "client");
    bson_document(&command, "driver");
    bson_string(&command, "name", "destrier");
    bson_string(&command, "version", "1");
    bson_close(&command);
    bson_document(&command, "os");
    bson_string(&command, "type", "unknown");
    bson_close(&command);
    bson_close(&command);
    return mongo_run_on(mongo, &command, "admin", hello, NULL, false);
}

// Whether `list` (of `count`) names `server`.
static bool mongo_server_listed(char **list, size_t count, const char *server) {
    for (size_t index = 0; index < count; index++) {
        if (strcasecmp(list[index], server) == 0) {
            return true;
        }
    }
    return false;
}

// A connection to the replica set's primary, or with `secondary` to one of
// its secondaries, signed in.
static char *mongo_connect_to(Database *database, MongoAddress *address, bool secondary,
                              Mongo **out) {
    Mongo *mongo = allocate_bytes(sizeof(Mongo));
    memset(mongo, 0, sizeof(Mongo));
    mongo->socket = -1;
    mongo->database = copy_text(address->name);
    mongo->owner = database;
    mongo->read_from = address->read_from;
    // The URL's servers, one after the other, until one answers; then the
    // replica set's primary, which it names, or for a secondary the other
    // members it lists.
    char *servers = copy_text(address->hosts);
    char **list = NULL;
    size_t count = split_in_place(servers, ',', &list);
    size_t listed = count;
    char **found_hosts = NULL;
    size_t found_count = 0;
    const unsigned char *hello = NULL;
    char *primary = NULL;
    char *failure = NULL;
    bool found_one = false;
    for (size_t index = 0;; index++) {
        const char *server = index < count         ? list[index]
                             : secondary            ? (index - count < found_count
                                                           ? found_hosts[index - count]
                                                           : NULL)
                             : index == count       ? primary
                                                    : NULL;
        if (server == NULL) {
            break;
        }
        if (mongo->socket >= 0) {
            destrier_tls_end(mongo->tls);
            mongo->tls = NULL;
            socket_close(mongo->socket);
            mongo->socket = -1;
        }
        free(failure);
        failure = mongo_open(mongo, address, server, &hello);
        if (failure != NULL) {
            continue;
        }
        BsonIter found;
        bool writable = bson_find(hello, "isWritablePrimary", &found) && found.type == 0x08 &&
                        found.value[0] != 0;
        if (!bson_find(hello, "setName", &found)) {
            failure = text_format(
                "MongoDB at %s is a standalone server, and transactions need a replica set: "
                "start it with `--replSet rs0` and run `rs.initiate()` once (one server alone "
                "is a fine replica set)",
                mongo->host);
            break;
        }
        int64_t wire = bson_find(hello, "maxWireVersion", &found) ? bson_integer(&found) : 0;
        if (wire < 17) {
            failure = text_format("MongoDB at %s is older than 6.0, which this program needs",
                                  mongo->host);
            break;
        }
        if (secondary) {
            bool is_secondary = bson_find(hello, "secondary", &found) && found.type == 0x08 &&
                                found.value[0] != 0;
            if (is_secondary) {
                found_one = true;
                break;
            }
            // The members it lists, not tried yet, come next.
            if (bson_find(hello, "hosts", &found) && found.type == 0x04) {
                BsonIter member;
                bson_iter_start(&member, found.value);
                while (bson_next(&member)) {
                    const char *text = bson_text(&member);
                    if (text != NULL && !mongo_server_listed(list, listed, text) &&
                        !mongo_server_listed(found_hosts, found_count, text)) {
                        found_hosts = realloc(found_hosts, (found_count + 1) * sizeof(char *));
                        found_hosts[found_count++] = copy_text(text);
                    }
                }
            }
            failure = text_format("no secondary of the replica set answers (tried %s)",
                                  address->hosts);
            continue;
        }
        if (writable) {
            found_one = true;
            break;
        }
        if (bson_find(hello, "primary", &found) && bson_text(&found) != NULL && primary == NULL) {
            primary = copy_text(bson_text(&found));
            index = count - 1;  // the primary next
            failure = text_format("MongoDB at %s is not the replica set's primary", mongo->host);
            continue;
        }
        failure = text_format("MongoDB at %s is not the replica set's primary, and names none",
                              mongo->host);
    }
    if (failure == NULL && !found_one) {
        failure = copy_text(secondary ? "no secondary of the replica set answers"
                                      : "no server of the URL answers");
    }
    for (size_t index = 0; index < found_count; index++) {
        free(found_hosts[index]);
    }
    free(found_hosts);
    free(list);
    free(servers);
    free(primary);
    if (failure == NULL && address->user != NULL) {
        failure = mongo_sign_in(mongo, address);
    }
    if (failure == NULL && destrier_random_bytes(mongo->session, 16) != 0) {
        failure = copy_text("cannot make random bytes for a session");
    }
    // A UUID of version 4.
    mongo->session[6] = (unsigned char)((mongo->session[6] & 0x0F) | 0x40);
    mongo->session[8] = (unsigned char)((mongo->session[8] & 0x3F) | 0x80);
    if (failure != NULL) {
        mongo_close(mongo);
        return failure;
    }
    *out = mongo;
    return NULL;
}

static char *mongo_connect(Database *database, Connection *connection) {
    MongoAddress address;
    char *failure = mongo_address_parse(database->address, &address);
    Mongo *mongo = NULL;
    if (failure == NULL) {
        failure = mongo_connect_to(database, &address, false, &mongo);
    }
    mongo_address_free(&address);
    if (failure != NULL) {
        char *message = text_format("cannot connect to MongoDB: %s", failure);
        free(failure);
        return message;
    }
    connection->handle = mongo;
    return NULL;
}

// ----- Blocks that only read, on a secondary ----------------------------------------------
//
// With `readPreference=secondary` (or `secondaryPreferred`, `nearest`) in
// the URL, an atomic block that the compiler found only reads the database
// runs on a secondary, so that reads spread over the replica set. MongoDB's
// transactions run on the primary only, so such a block is no transaction:
// each of its reads is a snapshot read (`readConcern: snapshot`), the first
// at the secondary's latest time and the others at that same time
// (`atClusterTime`), so the block still sees the database as one moment,
// as it would alone. A secondary can be a little behind the primary: a block
// may not see what another block just wrote. A block that writes, and every
// statement outside atomic blocks, stays on the primary. With `secondary`
// a block fails when no secondary answers; with the others it then runs on
// the primary as before.

// Begins a block that only reads: true when it runs on a secondary.
static char *mongo_read_begin(Mongo *mongo, bool *on_secondary) {
    *on_secondary = false;
    if (mongo->read_from == 0) {
        return NULL;
    }
    if (mongo->reader != NULL && mongo->reader->broken) {
        mongo_close(mongo->reader);
        mongo->reader = NULL;
    }
    if (mongo->reader == NULL && mongo->read_from == 2 && mongo->reader_missed_at != 0 &&
        milliseconds_now() - mongo->reader_missed_at < 30000) {
        return NULL;  // on the primary
    }
    if (mongo->reader == NULL) {
        MongoAddress address;
        char *failure = mongo_address_parse(mongo->owner->address, &address);
        if (failure == NULL) {
            failure = mongo_connect_to(mongo->owner, &address, true, &mongo->reader);
        }
        mongo_address_free(&address);
        if (failure != NULL) {
            if (mongo->read_from == 2) {
                free(failure);
                mongo->reader_missed_at = milliseconds_now();
                return NULL;  // on the primary
            }
            char *message = text_format("cannot read from a MongoDB secondary: %s", failure);
            free(failure);
            return message;
        }
    }
    mongo->reading = true;
    mongo->snapshot_known = false;
    *on_secondary = true;
    return NULL;
}

// The name of a command (its first key).
static const char *mongo_command_name(const Bson *command) {
    return command->text.length > 5 ? (const char *)command->text.bytes + 5 : "";
}

// Runs a read of a block on the secondary, at the block's snapshot.
static char *mongo_read_run(Mongo *mongo, Bson *command, const char *database,
                            const unsigned char **reply, int *code) {
    Mongo *reader = mongo->reader;
    const char *name = mongo_command_name(command);
    bool snapshot = strcmp(name, "find") == 0 || strcmp(name, "aggregate") == 0 ||
                    strcmp(name, "distinct") == 0;
    if (snapshot) {
        bson_document(command, "readConcern");
        bson_string(command, "level", "snapshot");
        if (mongo->snapshot_known) {
            bson_value(command, "atClusterTime", 0x11, mongo->snapshot_time, 8);
        }
        bson_close(command);
    }
    // A secondary answers only a command that allows it.
    bson_document(command, "$readPreference");
    bson_string(command, "mode", "secondaryPreferred");
    bson_close(command);
    char *failure = mongo_run_on(reader, command, database, reply, code, false);
    if (failure != NULL) {
        return failure;
    }
    if (snapshot && !mongo->snapshot_known) {
        BsonIter found;
        BsonIter time;
        bool given = (bson_find(*reply, "cursor", &found) && found.type == 0x03 &&
                      bson_find(found.value, "atClusterTime", &time)) ||
                     bson_find(*reply, "atClusterTime", &time);
        if (given && time.type == 0x11) {
            memcpy(mongo->snapshot_time, time.value, 8);
            mongo->snapshot_known = true;
        }
    }
    return NULL;
}

static void mongo_disconnect(Connection *connection) {
    Mongo *mongo = connection->handle;
    if (mongo == NULL) {
        return;
    }
    if (mongo->socket >= 0 && !mongo->broken) {
        Bson command = {0};
        const unsigned char *reply;
        bson_open(&command);
        bson_array(&command, "endSessions");
        bson_document(&command, "0");
        bson_binary(&command, "id", 4, mongo->session, 16);
        bson_close(&command);
        bson_close(&command);
        free(mongo_run_on(mongo, &command, "admin", &reply, NULL, false));
    }
    mongo_close(mongo);
}

// ----- Transactions -----------------------------------------------------------------------
//
// A transaction inserting many rows would take a round trip per row for
// its id, one per reference checked and one per insert, and a block of
// 100,000 rows outlived MongoDB's limit on a transaction (60 seconds). So
// in a transaction:
//
// - ids are taken from the counter in blocks that double (1, 2, 4... up to
//   1,024 at once), and those left unused are given back at the end when
//   no other connection took ids since, so that the ids stay those one at
//   a time would give;
// - a reference found to exist (or inserted) is known for the rest of the
//   transaction, until it updates or deletes rows;
// - an insert that cannot fail on a unique key (the table has none but its
//   id, counted here) is held back and sent with the others of its
//   collection in one `insert`, before any other statement runs and at
//   the commit.

#define MONGO_HELD_ROWS 1000
#define MONGO_HELD_BYTES (4 * 1024 * 1024)
#define MONGO_ID_BLOCK 1024

static uint64_t mongo_text_hash(const char *bytes, size_t length) {
    uint64_t hash = 1469598103934665603ULL;
    for (size_t index = 0; index < length; index++) {
        hash = (hash ^ (unsigned char)bytes[index]) * 1099511628211ULL;
    }
    return hash ^ (hash >> 29);
}

// The key of a value of `collection` in the set of known references: the
// collection's name, a NUL, the BSON type, then the value's bytes in hex.
static char *known_key(const char *collection, unsigned char type, const unsigned char *value,
                       size_t length) {
    size_t name = strlen(collection);
    char *key = allocate_bytes(name + 4 + length * 2 + 1);
    memcpy(key, collection, name);
    size_t at = name;
    key[at++] = '/';
    snprintf(key + at, 3, "%02x", type);
    at += 2;
    for (size_t index = 0; index < length; index++) {
        snprintf(key + at, 3, "%02x", value[index]);
        at += 2;
    }
    key[at] = '\0';
    return key;
}

static bool known_has(Mongo *mongo, const char *key) {
    MongoKnown *known = mongo->known;
    if (known == NULL || known->count == 0) {
        return false;
    }
    size_t mask = known->capacity - 1;
    size_t slot = (size_t)mongo_text_hash(key, strlen(key)) & mask;
    while (known->slots[slot] != NULL) {
        if (strcmp(known->slots[slot], key) == 0) {
            return true;
        }
        slot = (slot + 1) & mask;
    }
    return false;
}

// Adds `key` (kept by the set) to the known references.
static void known_add(Mongo *mongo, char *key) {
    if (known_has(mongo, key)) {
        free(key);
        return;
    }
    if (mongo->known == NULL) {
        mongo->known = allocate_bytes(sizeof(MongoKnown));
        memset(mongo->known, 0, sizeof(MongoKnown));
    }
    MongoKnown *known = mongo->known;
    if ((known->count + 1) * 2 > known->capacity) {
        size_t capacity = known->capacity == 0 ? 64 : known->capacity * 2;
        char **slots = calloc(capacity, sizeof(char *));
        if (slots == NULL) {
            out_of_memory();
        }
        for (size_t index = 0; index < known->capacity; index++) {
            char *kept = known->slots[index];
            if (kept == NULL) {
                continue;
            }
            size_t slot = (size_t)mongo_text_hash(kept, strlen(kept)) & (capacity - 1);
            while (slots[slot] != NULL) {
                slot = (slot + 1) & (capacity - 1);
            }
            slots[slot] = kept;
        }
        free(known->slots);
        known->slots = slots;
        known->capacity = capacity;
    }
    size_t mask = known->capacity - 1;
    size_t slot = (size_t)mongo_text_hash(key, strlen(key)) & mask;
    while (known->slots[slot] != NULL) {
        slot = (slot + 1) & mask;
    }
    known->slots[slot] = key;
    known->count++;
}

// Forgets the known references (rows may have been deleted).
static void known_forget(Mongo *mongo) {
    MongoKnown *known = mongo->known;
    if (known == NULL || known->count == 0) {
        return;
    }
    for (size_t index = 0; index < known->capacity; index++) {
        free(known->slots[index]);
        known->slots[index] = NULL;
    }
    known->count = 0;
}

// Sends the inserts held back, collection by collection.
static char *mongo_flush(Mongo *mongo) {
    char *failure = NULL;
    for (size_t index = 0; index < mongo->pending_count; index++) {
        MongoPending *pending = &mongo->pending[index];
        if (failure == NULL && pending->count > 0) {
            Bson command = {0};
            bson_open(&command);
            bson_string(&command, "insert", pending->collection);
            bson_array(&command, "documents");
            size_t offset = 0;
            for (size_t row = 0; row < pending->count; row++) {
                const unsigned char *document =
                    (const unsigned char *)pending->documents.bytes + offset;
                uint32_t length = bson_read_32(document);
                char item[16];
                bson_value(&command, bson_index((int)row, item), 0x03, document, length);
                offset += length;
            }
            bson_close(&command);
            bson_bool(&command, "ordered", true);
            const unsigned char *reply = NULL;
            int code = 0;
            failure = mongo_run(mongo, &command, &reply, &code, true);
        }
        free(pending->collection);
        free(pending->documents.bytes);
    }
    mongo->pending_count = 0;
    return failure;
}

// Drops the inserts held back (the transaction is undone).
static void mongo_pending_drop(Mongo *mongo) {
    for (size_t index = 0; index < mongo->pending_count; index++) {
        free(mongo->pending[index].collection);
        free(mongo->pending[index].documents.bytes);
    }
    mongo->pending_count = 0;
}

// Holds back the insert of `document` into `collection`; sends what is
// held when it grows large.
static char *mongo_hold(Mongo *mongo, const char *collection, const unsigned char *document) {
    MongoPending *pending = NULL;
    for (size_t index = 0; index < mongo->pending_count; index++) {
        if (strcmp(mongo->pending[index].collection, collection) == 0) {
            pending = &mongo->pending[index];
        }
    }
    if (pending == NULL) {
        mongo->pending = realloc(mongo->pending, (mongo->pending_count + 1) * sizeof(MongoPending));
        if (mongo->pending == NULL) {
            out_of_memory();
        }
        pending = &mongo->pending[mongo->pending_count++];
        memset(pending, 0, sizeof(MongoPending));
        pending->collection = copy_text(collection);
    }
    text_add(&pending->documents, (const char *)document, bson_read_32(document));
    pending->count++;
    if (pending->count >= MONGO_HELD_ROWS || pending->documents.length >= MONGO_HELD_BYTES) {
        return mongo_flush(mongo);
    }
    return NULL;
}

// Gives back the ids taken in the transaction and not used, when the
// counter still ends at them (no other connection took any since); else
// they stay this connection's.
static void mongo_ids_give_back(Mongo *mongo) {
    for (size_t index = 0; index < mongo->ids_count; index++) {
        MongoIds *ids = &mongo->ids[index];
        bool taken = ids->taken;
        ids->taken = false;
        ids->size = 1;
        if (!taken || ids->next > ids->last || mongo->broken) {
            continue;
        }
        Bson command = {0};
        bson_open(&command);
        bson_string(&command, "findAndModify", "destrier_counters");
        bson_document(&command, "query");
        bson_string(&command, "_id", ids->table);
        bson_int64(&command, "n", ids->last);
        bson_close(&command);
        bson_document(&command, "update");
        bson_document(&command, "$set");
        bson_int64(&command, "n", ids->next - 1);
        bson_close(&command);
        bson_close(&command);
        const unsigned char *reply = NULL;
        char *failure = mongo_run(mongo, &command, &reply, NULL, false);
        BsonIter value;
        if (failure == NULL && bson_find(reply, "value", &value) && value.type == 0x03) {
            ids->last = ids->next - 1;
        }
        free(failure);
    }
}

static void mongo_begin(Mongo *mongo) {
    mongo->transaction_number++;
    mongo->in_transaction = true;
    mongo->started = false;
    mongo->transaction_began = milliseconds_now();
    free(mongo->poisoned);
    mongo->poisoned = NULL;
    mongo_pending_drop(mongo);
    known_forget(mongo);
}

// Commits (or aborts) the transaction. A commit whose result is unknown is
// tried again, as MongoDB allows.
static char *mongo_end(Mongo *mongo, bool commit) {
    if (!mongo->in_transaction) {
        return NULL;
    }
    char *failure = NULL;
    if (commit && mongo->poisoned == NULL) {
        failure = mongo_flush(mongo);
        if (failure != NULL) {
            // The transaction failed: what follows says so.
            if (mongo->poisoned == NULL) {
                mongo->poisoned = failure;
            } else {
                free(failure);
            }
            failure = NULL;
        }
    }
    mongo_pending_drop(mongo);
    known_forget(mongo);
    if (mongo->started && (commit ? mongo->poisoned == NULL : true)) {
        for (int tries = 0; tries < 3; tries++) {
            Bson command = {0};
            const unsigned char *reply;
            bson_open(&command);
            bson_int32(&command, commit ? "commitTransaction" : "abortTransaction", 1);
            mongo_session_fields(mongo, &command);
            bson_int64(&command, "txnNumber", mongo->transaction_number);
            bson_bool(&command, "autocommit", false);
            bson_string(&command, "$db", "admin");
            bson_close(&command);
            free(failure);
            failure = mongo_round_trip(mongo, &command, &reply);
            bson_free(&command);
            if (failure != NULL) {
                mongo->broken = true;
                break;
            }
            bool transient = false;
            int code = 0;
            failure = mongo_reply_error(reply, &transient, &code);
            bool unknown = false;
            BsonIter found;
            if (failure != NULL && bson_find(reply, "errorLabels", &found) &&
                found.type == 0x04) {
                BsonIter label;
                bson_iter_start(&label, found.value);
                while (bson_next(&label)) {
                    const char *text = bson_text(&label);
                    unknown = unknown ||
                              (text != NULL && strcmp(text, "UnknownTransactionCommitResult") == 0);
                }
            }
            if (failure != NULL && commit && transient && current_group != NULL) {
                atomic_conflict = true;
            }
            if (!commit || !unknown) {
                break;
            }
        }
        if (!commit) {
            // An abort that fails leaves nothing to undo.
            free(failure);
            failure = NULL;
        }
    } else if (commit && mongo->poisoned != NULL) {
        failure = copy_text(mongo->poisoned);
    }
    mongo->in_transaction = false;
    mongo->started = false;
    free(mongo->poisoned);
    mongo->poisoned = NULL;
    mongo_ids_give_back(mongo);
    return failure;
}

// ----- The schema's description -----------------------------------------------------------
//
// The `mongo` backend describes the schema for this driver in lines that
// start with `#`, in the schema's expected description (and in a
// migration's statements, for its `data` block):
//
//     # table <name> <1 when it has an `id`>
//     # column <name> <kind> <optional 0/1> <unique 0/1> <table referred to or -> <on delete: cascade, clear, restrict or -> <default as JSON, or nothing>
//     # together <name>,<name>
//
// Kinds are the letters of the runtime's values: i Int, r Float, t text,
// b Bool, d Date, s Instant, u Uuid, v vector.

typedef struct MetaColumn {
    char *name;
    char kind;
    bool optional;
    bool unique;
    char *reference;
    char on_delete;
    char *fallback;
} MetaColumn;

typedef struct MetaTable {
    char *name;
    bool has_id;
    MetaColumn *columns;
    size_t count;
    char **together;
    size_t together_count;
} MetaTable;

struct MongoMeta {
    MetaTable *tables;
    size_t count;
};

static MongoMeta *mongo_meta_parse(const char *text) {
    MongoMeta *meta = allocate_bytes(sizeof(MongoMeta));
    memset(meta, 0, sizeof(MongoMeta));
    char *copy = copy_text(text);
    char **lines = NULL;
    size_t count = split_in_place(copy, '\n', &lines);
    MetaTable *table = NULL;
    for (size_t index = 0; index < count; index++) {
        char *line = lines[index];
        if (strncmp(line, "# ", 2) != 0) {
            continue;
        }
        char *words[8] = {0};
        int found = 0;
        char *cursor = line + 2;
        while (found < 8 && *cursor != '\0') {
            words[found++] = cursor;
            // The default, last, may hold spaces.
            if (found == 8) {
                break;
            }
            char *space = strchr(cursor, ' ');
            if (space == NULL) {
                break;
            }
            *space = '\0';
            cursor = space + 1;
        }
        if (found >= 3 && strcmp(words[0], "table") == 0) {
            meta->tables = realloc(meta->tables, (meta->count + 1) * sizeof(MetaTable));
            if (meta->tables == NULL) {
                out_of_memory();
            }
            table = &meta->tables[meta->count++];
            memset(table, 0, sizeof(MetaTable));
            table->name = copy_text(words[1]);
            table->has_id = strcmp(words[2], "1") == 0;
        } else if (found >= 7 && table != NULL && strcmp(words[0], "column") == 0) {
            table->columns = realloc(table->columns, (table->count + 1) * sizeof(MetaColumn));
            if (table->columns == NULL) {
                out_of_memory();
            }
            MetaColumn *column = &table->columns[table->count++];
            column->name = copy_text(words[1]);
            column->kind = words[2][0];
            column->optional = strcmp(words[3], "1") == 0;
            column->unique = strcmp(words[4], "1") == 0;
            column->reference = strcmp(words[5], "-") == 0 ? NULL : copy_text(words[5]);
            column->on_delete = words[6][0];
            column->fallback = found >= 8 && words[7][0] != '\0' ? copy_text(words[7]) : NULL;
        } else if (found >= 2 && table != NULL && strcmp(words[0], "together") == 0) {
            table->together =
                realloc(table->together, (table->together_count + 1) * sizeof(char *));
            if (table->together == NULL) {
                out_of_memory();
            }
            table->together[table->together_count++] = copy_text(words[1]);
        }
    }
    free(lines);
    free(copy);
    return meta;
}

// Descriptions are kept for the program's life: a connection may still use
// one that a migration replaced.
static MetaTable *meta_table(MongoMeta *meta, const char *name) {
    for (size_t index = 0; meta != NULL && index < meta->count; index++) {
        if (strcmp(meta->tables[index].name, name) == 0) {
            return &meta->tables[index];
        }
    }
    return NULL;
}

static MetaColumn *meta_column(MetaTable *table, const char *name) {
    for (size_t index = 0; table != NULL && index < table->count; index++) {
        if (strcmp(table->columns[index].name, name) == 0) {
            return &table->columns[index];
        }
    }
    return NULL;
}

static MongoMeta *mongo_meta(Mongo *mongo) {
    return atomic_load_explicit(&mongo->owner->mongo_meta, memory_order_acquire);
}

static void mongo_meta_set(Database *database, const char *text) {
    atomic_store_explicit(&database->mongo_meta, mongo_meta_parse(text), memory_order_release);
}

// A column's field in a document: `id` is MongoDB's `_id`.
static const char *field_of(const char *column) {
    return strcmp(column, "id") == 0 ? "_id" : column;
}

// ----- Reading the statements' SQL -------------------------------------------------------

/* Android's <linux/tty.h> (through <sys/ioctl.h>) names a line discipline N_NULL. */
#undef N_NULL
typedef enum {
    N_COLUMN,
    N_PARAMETER,
    N_TEXT,
    N_INTEGER,
    N_REAL,
    N_TRUE,
    N_FALSE,
    N_NULL,
    N_ARITHMETIC,
    N_NEGATE,
    N_NOT,
    N_AND,
    N_OR,
    N_COMPARE,
    N_IS_NULL,
    N_LIKE,
    N_IN_LIST,
    N_IN_SELECT,
    N_EXISTS,
    N_SELECT,
    N_CALL,
    N_EXCLUDED,
    N_STAR,
} NodeKind;

typedef struct Select Select;

typedef struct Node {
    NodeKind kind;
    // N_ARITHMETIC: + - * / | (concatenation); N_COMPARE: = ! (<>) < l (<=)
    // > g (>=).
    char operator;
    // N_IS_NULL, N_IN_*, N_EXISTS: negated; N_LIKE: ignoring case.
    bool negated;
    // N_COLUMN: the table or alias (or NULL) and the name; N_TEXT: the
    // text; N_CALL: the function, in lowercase; N_EXCLUDED: the column.
    char *table;
    char *name;
    int64_t integer;
    double real;
    struct Node **items;
    size_t count;
    Select *select;
} Node;

typedef struct Source {
    char *table;
    Select *select;
    char *alias;
} Source;

typedef struct Join {
    bool keep;
    Source source;
    Node *on;
} Join;

typedef struct Key {
    Node *value;
    bool descending;
} Key;

struct Select {
    Node **columns;
    char **names;
    size_t column_count;
    bool has_from;
    Source from;
    Join *joins;
    size_t join_count;
    Node *where;
    // `GROUP BY`: one value, or NULL.
    Node *group;
    Key *order;
    size_t order_count;
    int64_t limit;
    int64_t offset;
};

typedef enum { S_SELECT, S_INSERT, S_UPDATE, S_DELETE, S_TRANSACTION } StatementKind;

typedef struct Assignment {
    char *column;
    Node *value;
} Assignment;

typedef struct Parsed {
    StatementKind kind;
    Select *select;
    char *table;
    // Insert: the columns, then the rows' values (or a select).
    char **columns;
    size_t column_count;
    Node **values;
    bool defaults;
    // Insert: 0 none, 'i' ignore, 'u' update; the key.
    char conflict;
    char **keys;
    size_t key_count;
    Assignment *set;
    size_t set_count;
    Node *where;
    Node **returning;
    size_t returning_count;
    // A transaction statement: B begin, C commit, R rollback, S savepoint,
    // L release, T rollback to; and the savepoint's name.
    char action;
    char *savepoint;
} Parsed;

typedef struct Lexer {
    const char *at;
    // The token: kind ('w' word, 'q' quoted name, 's' string, 'n' number,
    // 'p' parameter, 'e' end, or the punctuation's first byte), its text.
    char kind;
    Text text;
    jmp_buf *fail;
    char *failure;
} Lexer;

static _Noreturn void sql_fail(Lexer *lexer, const char *what) {
    if (lexer->failure == NULL) {
        lexer->failure = text_format("MongoDB cannot run this statement: %s near `%.30s`", what,
                                     lexer->at);
    }
    destrier_longjmp(*lexer->fail, 1);
}

static void lex(Lexer *lexer) {
    lexer->text.length = 0;
    if (lexer->text.bytes != NULL) {
        lexer->text.bytes[0] = '\0';
    }
    while (isspace((unsigned char)*lexer->at)) {
        lexer->at++;
    }
    char first = *lexer->at;
    if (first == '\0') {
        lexer->kind = 'e';
        return;
    }
    if (isalpha((unsigned char)first) || first == '_') {
        const char *start = lexer->at;
        while (isalnum((unsigned char)*lexer->at) || *lexer->at == '_') {
            lexer->at++;
        }
        text_add(&lexer->text, start, (size_t)(lexer->at - start));
        lexer->kind = 'w';
        return;
    }
    if (first == '"' || first == '`') {
        lexer->at++;
        while (*lexer->at != first || lexer->at[1] == first) {
            if (*lexer->at == '\0') {
                sql_fail(lexer, "a quoted name is not closed");
            }
            if (*lexer->at == first) {
                lexer->at++;
            }
            text_add(&lexer->text, lexer->at++, 1);
        }
        lexer->at++;
        lexer->kind = 'q';
        if (lexer->text.bytes == NULL) {
            text_add_c(&lexer->text, "");
        }
        return;
    }
    if (first == '\'') {
        lexer->at++;
        while (*lexer->at != '\'' || lexer->at[1] == '\'') {
            if (*lexer->at == '\0') {
                sql_fail(lexer, "a string is not closed");
            }
            if (*lexer->at == '\'') {
                lexer->at++;
            }
            text_add(&lexer->text, lexer->at++, 1);
        }
        lexer->at++;
        lexer->kind = 's';
        if (lexer->text.bytes == NULL) {
            text_add_c(&lexer->text, "");
        }
        return;
    }
    if (isdigit((unsigned char)first)) {
        const char *start = lexer->at;
        while (isdigit((unsigned char)*lexer->at) || *lexer->at == '.' || *lexer->at == 'e' ||
               *lexer->at == 'E' ||
               ((*lexer->at == '-' || *lexer->at == '+') &&
                (lexer->at[-1] == 'e' || lexer->at[-1] == 'E'))) {
            lexer->at++;
        }
        text_add(&lexer->text, start, (size_t)(lexer->at - start));
        lexer->kind = 'n';
        return;
    }
    if (first == '$' && isdigit((unsigned char)lexer->at[1])) {
        const char *start = ++lexer->at;
        while (isdigit((unsigned char)*lexer->at)) {
            lexer->at++;
        }
        text_add(&lexer->text, start, (size_t)(lexer->at - start));
        lexer->kind = 'p';
        return;
    }
    const char *two[] = {"<>", "<=", ">=", "!=", "||"};
    for (size_t index = 0; index < 5; index++) {
        if (strncmp(lexer->at, two[index], 2) == 0) {
            text_add(&lexer->text, lexer->at, 2);
            lexer->at += 2;
            lexer->kind = two[index][0] == '<' && two[index][1] == '>' ? '!'
                          : two[index][0] == '<'                       ? 'l'
                          : two[index][0] == '>'                       ? 'g'
                          : two[index][0] == '!'                       ? '!'
                                                                       : '|';
            return;
        }
    }
    text_add(&lexer->text, lexer->at, 1);
    lexer->kind = *lexer->at++;
}

static bool is_word(Lexer *lexer, const char *word) {
    return lexer->kind == 'w' && strcasecmp(lexer->text.bytes, word) == 0;
}

static bool take_word(Lexer *lexer, const char *word) {
    if (is_word(lexer, word)) {
        lex(lexer);
        return true;
    }
    return false;
}

static void expect_word(Lexer *lexer, const char *word) {
    if (!take_word(lexer, word)) {
        char what[64];
        snprintf(what, sizeof what, "`%s` was expected", word);
        sql_fail(lexer, what);
    }
}

static bool take(Lexer *lexer, char kind) {
    if (lexer->kind == kind) {
        lex(lexer);
        return true;
    }
    return false;
}

static void expect(Lexer *lexer, char kind) {
    if (!take(lexer, kind)) {
        char what[32];
        snprintf(what, sizeof what, "`%c` was expected", kind);
        sql_fail(lexer, what);
    }
}

// A name: quoted, or a word that is not a keyword.
static char *take_name(Lexer *lexer) {
    if (lexer->kind != 'q' && lexer->kind != 'w') {
        sql_fail(lexer, "a name was expected");
    }
    char *name = copy_text(lexer->text.bytes);
    lex(lexer);
    return name;
}

static Node *node_new(NodeKind kind) {
    Node *node = allocate_bytes(sizeof(Node));
    memset(node, 0, sizeof(Node));
    node->kind = kind;
    return node;
}

static void node_add(Node *node, Node *item) {
    node->items = realloc(node->items, (node->count + 1) * sizeof(Node *));
    if (node->items == NULL) {
        out_of_memory();
    }
    node->items[node->count++] = item;
}

static Select *parse_select(Lexer *lexer);
static Node *parse_expression(Lexer *lexer);

static bool starts_select(Lexer *lexer) {
    return is_word(lexer, "SELECT");
}

static Node *parse_primary(Lexer *lexer) {
    Node *node;
    switch (lexer->kind) {
    case 'p':
        node = node_new(N_PARAMETER);
        node->integer = strtoll(lexer->text.bytes, NULL, 10);
        lex(lexer);
        return node;
    case 's':
        node = node_new(N_TEXT);
        node->name = copy_text(lexer->text.bytes);
        lex(lexer);
        return node;
    case 'n':
        if (strpbrk(lexer->text.bytes, ".eE") != NULL) {
            node = node_new(N_REAL);
            node->real = strtod(lexer->text.bytes, NULL);
        } else {
            node = node_new(N_INTEGER);
            node->integer = strtoll(lexer->text.bytes, NULL, 10);
        }
        lex(lexer);
        return node;
    case '*':
        lex(lexer);
        return node_new(N_STAR);
    case '(':
        lex(lexer);
        if (starts_select(lexer)) {
            node = node_new(N_SELECT);
            node->select = parse_select(lexer);
        } else {
            node = parse_expression(lexer);
        }
        expect(lexer, ')');
        return node;
    case '-':
        lex(lexer);
        node = node_new(N_NEGATE);
        node_add(node, parse_primary(lexer));
        return node;
    case 'q':
    case 'w':
        break;
    default:
        sql_fail(lexer, "a value was expected");
    }
    if (lexer->kind == 'w') {
        if (take_word(lexer, "TRUE")) {
            return node_new(N_TRUE);
        }
        if (take_word(lexer, "FALSE")) {
            return node_new(N_FALSE);
        }
        if (take_word(lexer, "NULL")) {
            return node_new(N_NULL);
        }
        if (is_word(lexer, "EXISTS")) {
            lex(lexer);
            expect(lexer, '(');
            node = node_new(N_EXISTS);
            node->select = parse_select(lexer);
            expect(lexer, ')');
            return node;
        }
        if (is_word(lexer, "excluded")) {
            const char *after = lexer->at;
            lex(lexer);
            if (take(lexer, '.')) {
                node = node_new(N_EXCLUDED);
                node->name = take_name(lexer);
                return node;
            }
            lexer->at = after;
            lexer->kind = 'w';
            lexer->text.length = 0;
            text_add_c(&lexer->text, "excluded");
        }
    }
    bool quoted = lexer->kind == 'q';
    char *name = take_name(lexer);
    if (!quoted && lexer->kind == '(') {
        // A function.
        lex(lexer);
        node = node_new(N_CALL);
        for (char *letter = name; *letter != '\0'; letter++) {
            *letter = (char)tolower((unsigned char)*letter);
        }
        node->name = name;
        while (lexer->kind != ')') {
            node_add(node, parse_expression(lexer));
            if (!take(lexer, ',')) {
                break;
            }
        }
        expect(lexer, ')');
        return node;
    }
    node = node_new(N_COLUMN);
    if (take(lexer, '.')) {
        node->table = name;
        node->name = take_name(lexer);
    } else {
        node->name = name;
    }
    return node;
}

static Node *parse_product(Lexer *lexer) {
    Node *left = parse_primary(lexer);
    while (lexer->kind == '*' || lexer->kind == '/') {
        char operator = lexer->kind;
        lex(lexer);
        Node *node = node_new(N_ARITHMETIC);
        node->operator = operator;
        node_add(node, left);
        node_add(node, parse_primary(lexer));
        left = node;
    }
    return left;
}

static Node *parse_sum(Lexer *lexer) {
    Node *left = parse_product(lexer);
    while (lexer->kind == '+' || lexer->kind == '-' || lexer->kind == '|') {
        char operator = lexer->kind;
        lex(lexer);
        Node *node = node_new(N_ARITHMETIC);
        node->operator = operator;
        node_add(node, left);
        node_add(node, parse_product(lexer));
        left = node;
    }
    return left;
}

static Node *parse_predicate(Lexer *lexer) {
    Node *left = parse_sum(lexer);
    for (;;) {
        char kind = lexer->kind;
        if (kind == '=' || kind == '!' || kind == '<' || kind == 'l' || kind == '>' ||
            kind == 'g') {
            lex(lexer);
            Node *node = node_new(N_COMPARE);
            node->operator = kind;
            node_add(node, left);
            node_add(node, parse_sum(lexer));
            left = node;
            continue;
        }
        if (is_word(lexer, "IS")) {
            lex(lexer);
            Node *node = node_new(N_IS_NULL);
            node->negated = take_word(lexer, "NOT");
            expect_word(lexer, "NULL");
            node_add(node, left);
            left = node;
            continue;
        }
        bool negated = false;
        const char *before = lexer->at;
        Text saved = {0};
        if (is_word(lexer, "NOT")) {
            text_add_c(&saved, lexer->text.bytes);
            lex(lexer);
            negated = true;
            if (!is_word(lexer, "IN") && !is_word(lexer, "LIKE") &&
                !is_word(lexer, "BETWEEN")) {
                lexer->at = before;
                lexer->kind = 'w';
                lexer->text.length = 0;
                text_add_c(&lexer->text, saved.bytes);
                free(saved.bytes);
                return left;
            }
        }
        free(saved.bytes);
        if (take_word(lexer, "LIKE")) {
            Node *node = node_new(N_LIKE);
            node_add(node, left);
            node_add(node, parse_sum(lexer));
            if (take_word(lexer, "ESCAPE")) {
                parse_primary(lexer);
            }
            if (negated) {
                Node *not = node_new(N_NOT);
                node_add(not, node);
                node = not;
            }
            left = node;
            continue;
        }
        if (take_word(lexer, "BETWEEN")) {
            Node *low = parse_sum(lexer);
            expect_word(lexer, "AND");
            Node *high = parse_sum(lexer);
            Node *above = node_new(N_COMPARE);
            above->operator = 'g';
            node_add(above, left);
            node_add(above, low);
            Node *below = node_new(N_COMPARE);
            below->operator = 'l';
            node_add(below, left);
            node_add(below, high);
            Node *both = node_new(N_AND);
            node_add(both, above);
            node_add(both, below);
            if (negated) {
                Node *not = node_new(N_NOT);
                node_add(not, both);
                both = not;
            }
            left = both;
            continue;
        }
        if (take_word(lexer, "IN")) {
            expect(lexer, '(');
            Node *node;
            if (starts_select(lexer)) {
                node = node_new(N_IN_SELECT);
                node->select = parse_select(lexer);
                node_add(node, left);
            } else {
                node = node_new(N_IN_LIST);
                node_add(node, left);
                while (lexer->kind != ')') {
                    node_add(node, parse_expression(lexer));
                    if (!take(lexer, ',')) {
                        break;
                    }
                }
            }
            expect(lexer, ')');
            node->negated = negated;
            left = node;
            continue;
        }
        return left;
    }
}

static Node *parse_negation(Lexer *lexer) {
    if (take_word(lexer, "NOT")) {
        Node *node = node_new(N_NOT);
        node_add(node, parse_negation(lexer));
        return node;
    }
    return parse_predicate(lexer);
}

static Node *parse_conjunction(Lexer *lexer) {
    Node *left = parse_negation(lexer);
    while (take_word(lexer, "AND")) {
        Node *node = node_new(N_AND);
        node_add(node, left);
        node_add(node, parse_negation(lexer));
        left = node;
    }
    return left;
}

static Node *parse_expression(Lexer *lexer) {
    Node *left = parse_conjunction(lexer);
    while (take_word(lexer, "OR")) {
        Node *node = node_new(N_OR);
        node_add(node, left);
        node_add(node, parse_conjunction(lexer));
        left = node;
    }
    return left;
}

static bool is_clause_word(Lexer *lexer) {
    static const char *const words[] = {"FROM", "WHERE", "ORDER", "LIMIT", "OFFSET", "JOIN",
                                        "LEFT", "INNER", "ON", "GROUP", "UNION", "RETURNING"};
    for (size_t index = 0; index < sizeof words / sizeof *words; index++) {
        if (is_word(lexer, words[index])) {
            return true;
        }
    }
    return false;
}

static void parse_source(Lexer *lexer, Source *source) {
    memset(source, 0, sizeof(Source));
    if (take(lexer, '(')) {
        source->select = parse_select(lexer);
        expect(lexer, ')');
    } else {
        source->table = take_name(lexer);
    }
    if (take_word(lexer, "AS") || ((lexer->kind == 'q' || lexer->kind == 'w') &&
                                   !is_clause_word(lexer))) {
        source->alias = take_name(lexer);
    } else if (source->table != NULL) {
        source->alias = copy_text(source->table);
    } else {
        source->alias = copy_text("");
    }
}

static Select *parse_select(Lexer *lexer) {
    expect_word(lexer, "SELECT");
    Select *select = allocate_bytes(sizeof(Select));
    memset(select, 0, sizeof(Select));
    select->limit = -1;
    do {
        select->columns = realloc(select->columns, (select->column_count + 1) * sizeof(Node *));
        select->names = realloc(select->names, (select->column_count + 1) * sizeof(char *));
        if (select->columns == NULL || select->names == NULL) {
            out_of_memory();
        }
        Node *column = parse_expression(lexer);
        char *name = NULL;
        if (take_word(lexer, "AS")) {
            name = take_name(lexer);
        } else if (column->kind == N_COLUMN) {
            name = copy_text(column->name);
        } else {
            name = text_format("c%zu", select->column_count);
        }
        select->columns[select->column_count] = column;
        select->names[select->column_count++] = name;
    } while (take(lexer, ','));
    if (take_word(lexer, "FROM")) {
        select->has_from = true;
        parse_source(lexer, &select->from);
        for (;;) {
            bool keep = false;
            if (take_word(lexer, "LEFT")) {
                keep = true;
                take_word(lexer, "OUTER");
            } else {
                take_word(lexer, "INNER");
            }
            if (!take_word(lexer, "JOIN")) {
                if (keep) {
                    sql_fail(lexer, "`JOIN` was expected");
                }
                break;
            }
            select->joins = realloc(select->joins, (select->join_count + 1) * sizeof(Join));
            if (select->joins == NULL) {
                out_of_memory();
            }
            Join *join = &select->joins[select->join_count++];
            join->keep = keep;
            parse_source(lexer, &join->source);
            expect_word(lexer, "ON");
            join->on = parse_expression(lexer);
        }
    }
    if (take_word(lexer, "WHERE")) {
        select->where = parse_expression(lexer);
    }
    if (take_word(lexer, "GROUP")) {
        expect_word(lexer, "BY");
        select->group = parse_expression(lexer);
    }
    if (take_word(lexer, "ORDER")) {
        expect_word(lexer, "BY");
        do {
            select->order = realloc(select->order, (select->order_count + 1) * sizeof(Key));
            if (select->order == NULL) {
                out_of_memory();
            }
            Key *key = &select->order[select->order_count++];
            key->value = parse_expression(lexer);
            key->descending = take_word(lexer, "DESC");
            if (!key->descending) {
                take_word(lexer, "ASC");
            }
            // MongoDB puts null first going up and last going down, as
            // the statements ask for.
            if (take_word(lexer, "NULLS")) {
                if (!take_word(lexer, "FIRST")) {
                    expect_word(lexer, "LAST");
                }
            }
        } while (take(lexer, ','));
    }
    if (take_word(lexer, "LIMIT")) {
        if (lexer->kind != 'n') {
            sql_fail(lexer, "a number was expected");
        }
        select->limit = strtoll(lexer->text.bytes, NULL, 10);
        lex(lexer);
    }
    if (take_word(lexer, "OFFSET")) {
        if (lexer->kind != 'n') {
            sql_fail(lexer, "a number was expected");
        }
        select->offset = strtoll(lexer->text.bytes, NULL, 10);
        lex(lexer);
    }
    return select;
}

static Node **parse_list(Lexer *lexer, size_t *count) {
    Node **items = NULL;
    *count = 0;
    do {
        items = realloc(items, (*count + 1) * sizeof(Node *));
        if (items == NULL) {
            out_of_memory();
        }
        items[(*count)++] = parse_expression(lexer);
    } while (take(lexer, ','));
    return items;
}

static Assignment *parse_assignments(Lexer *lexer, size_t *count) {
    Assignment *set = NULL;
    *count = 0;
    do {
        set = realloc(set, (*count + 1) * sizeof(Assignment));
        if (set == NULL) {
            out_of_memory();
        }
        set[*count].column = take_name(lexer);
        expect(lexer, '=');
        set[*count].value = parse_expression(lexer);
        (*count)++;
    } while (take(lexer, ','));
    return set;
}

static void parse_returning(Lexer *lexer, Parsed *parsed) {
    if (take_word(lexer, "RETURNING")) {
        parsed->returning = parse_list(lexer, &parsed->returning_count);
    }
}

static char *parse_statement(const char *text, Parsed *parsed) {
    memset(parsed, 0, sizeof(Parsed));
    jmp_buf fail;
    Lexer lexer = {.at = text, .fail = &fail};
    if (destrier_setjmp(fail) != 0) {
        free(lexer.text.bytes);
        return lexer.failure;
    }
    lex(&lexer);
    if (is_word(&lexer, "SELECT")) {
        parsed->kind = S_SELECT;
        parsed->select = parse_select(&lexer);
    } else if (take_word(&lexer, "INSERT")) {
        parsed->kind = S_INSERT;
        expect_word(&lexer, "INTO");
        parsed->table = take_name(&lexer);
        if (take(&lexer, '(')) {
            do {
                parsed->columns =
                    realloc(parsed->columns, (parsed->column_count + 1) * sizeof(char *));
                if (parsed->columns == NULL) {
                    out_of_memory();
                }
                parsed->columns[parsed->column_count++] = take_name(&lexer);
            } while (take(&lexer, ','));
            expect(&lexer, ')');
        }
        if (take_word(&lexer, "VALUES")) {
            expect(&lexer, '(');
            size_t count = 0;
            parsed->values = parse_list(&lexer, &count);
            if (count != parsed->column_count) {
                sql_fail(&lexer, "the values are not as many as the columns");
            }
            expect(&lexer, ')');
        } else if (take_word(&lexer, "DEFAULT")) {
            expect_word(&lexer, "VALUES");
            parsed->defaults = true;
        } else {
            parsed->select = parse_select(&lexer);
        }
        if (take_word(&lexer, "ON")) {
            expect_word(&lexer, "CONFLICT");
            if (take(&lexer, '(')) {
                do {
                    parsed->keys = realloc(parsed->keys, (parsed->key_count + 1) * sizeof(char *));
                    if (parsed->keys == NULL) {
                        out_of_memory();
                    }
                    parsed->keys[parsed->key_count++] = take_name(&lexer);
                } while (take(&lexer, ','));
                expect(&lexer, ')');
            }
            expect_word(&lexer, "DO");
            if (take_word(&lexer, "NOTHING")) {
                parsed->conflict = 'i';
            } else {
                expect_word(&lexer, "UPDATE");
                expect_word(&lexer, "SET");
                parsed->conflict = 'u';
                parsed->set = parse_assignments(&lexer, &parsed->set_count);
            }
        }
        parse_returning(&lexer, parsed);
    } else if (take_word(&lexer, "UPDATE")) {
        parsed->kind = S_UPDATE;
        parsed->table = take_name(&lexer);
        expect_word(&lexer, "SET");
        parsed->set = parse_assignments(&lexer, &parsed->set_count);
        if (take_word(&lexer, "WHERE")) {
            parsed->where = parse_expression(&lexer);
        }
        parse_returning(&lexer, parsed);
    } else if (take_word(&lexer, "DELETE")) {
        parsed->kind = S_DELETE;
        expect_word(&lexer, "FROM");
        parsed->table = take_name(&lexer);
        if (take_word(&lexer, "WHERE")) {
            parsed->where = parse_expression(&lexer);
        }
    } else if (take_word(&lexer, "BEGIN") || take_word(&lexer, "START")) {
        parsed->kind = S_TRANSACTION;
        parsed->action = 'B';
        if (take_word(&lexer, "READ")) {
            take_word(&lexer, "ONLY");
            parsed->action = 'O';  // a block that only reads (`mongo_read_begin`)
        }
        lexer.kind = 'e';
    } else if (take_word(&lexer, "COMMIT")) {
        parsed->kind = S_TRANSACTION;
        parsed->action = 'C';
    } else if (take_word(&lexer, "ROLLBACK")) {
        parsed->kind = S_TRANSACTION;
        parsed->action = 'R';
        if (take_word(&lexer, "TO")) {
            take_word(&lexer, "SAVEPOINT");
            parsed->action = 'T';
            parsed->savepoint = take_name(&lexer);
        }
    } else if (take_word(&lexer, "SAVEPOINT")) {
        parsed->kind = S_TRANSACTION;
        parsed->action = 'S';
        parsed->savepoint = take_name(&lexer);
    } else if (take_word(&lexer, "RELEASE")) {
        parsed->kind = S_TRANSACTION;
        take_word(&lexer, "SAVEPOINT");
        parsed->action = 'L';
        parsed->savepoint = take_name(&lexer);
    } else if (take_word(&lexer, "DESTRIER")) {
        // The lock of an atomic block running again (see `mongo_lock`).
        parsed->kind = S_TRANSACTION;
        parsed->action = take_word(&lexer, "LOCK") ? 'K' : 'U';
        lexer.kind = 'e';
    } else {
        sql_fail(&lexer, "only SELECT, INSERT, UPDATE and DELETE run on MongoDB");
    }
    take(&lexer, ';');
    if (lexer.kind != 'e') {
        sql_fail(&lexer, "the statement goes on after its end");
    }
    free(lexer.text.bytes);
    return NULL;
}

// Statements read, by their text, for every connection (they are never
// changed once read, nor freed).
#define PARSED_KEPT 512

typedef struct ParsedEntry {
    uint64_t hash;
    char *text;
    Parsed parsed;
} ParsedEntry;

static pthread_mutex_t parsed_lock = PTHREAD_MUTEX_INITIALIZER;
static ParsedEntry parsed_kept[PARSED_KEPT];
static size_t parsed_count = 0;

static char *statement_parsed(const char *text, Parsed **out) {
    uint64_t hash = statement_hash(text, "");
    pthread_mutex_lock(&parsed_lock);
    for (size_t index = 0; index < parsed_count; index++) {
        if (parsed_kept[index].hash == hash && strcmp(parsed_kept[index].text, text) == 0) {
            *out = &parsed_kept[index].parsed;
            pthread_mutex_unlock(&parsed_lock);
            return NULL;
        }
    }
    pthread_mutex_unlock(&parsed_lock);
    Parsed *parsed = allocate_bytes(sizeof(Parsed));
    char *failure = parse_statement(text, parsed);
    if (failure != NULL) {
        free(parsed);
        return failure;
    }
    pthread_mutex_lock(&parsed_lock);
    if (parsed_count < PARSED_KEPT) {
        ParsedEntry *entry = &parsed_kept[parsed_count];
        entry->hash = hash;
        entry->text = copy_text(text);
        entry->parsed = *parsed;
        free(parsed);
        // Seen by others only once whole.
        atomic_thread_fence(memory_order_release);
        parsed_count++;
        *out = &entry->parsed;
    } else {
        // Past the limit, each is read again (and kept by the caller's
        // thread for the program's life: few programs have this many).
        *out = parsed;
    }
    pthread_mutex_unlock(&parsed_lock);
    return NULL;
}

// ----- Statements as aggregation pipelines -------------------------------------------------
//
// In a pipeline, each row is a document holding each table's (or alias's)
// row under its own field, `a<n>`; a pipeline inside another (a join, a
// subquery) sees the outer rows as variables `$$v<n>`, which each
// `$lookup` binds. Conditions follow SQL's logic of three values: a
// comparison with null is null, which no row passes, and `NOT` of null is
// null too.

typedef struct ScopeItem {
    const char *alias;
    int number;
    MetaTable *table;
    // A source that is a select: its columns' names.
    Select *inner;
    // Rows of a `LEFT JOIN`, which may be missing.
    bool nullable;
} ScopeItem;

typedef struct Scope {
    struct Scope *outer;
    ScopeItem items[16];
    size_t count;
    // The pipeline's documents are the rows themselves (an update's).
    bool root;
} Scope;

typedef struct Placed {
    Node *node;
    int number;
    // A subquery run before the statement: its values (a BSON array), or
    // NULL when a `$lookup` gives them as field `s<number>`.
    unsigned char *values;
} Placed;

typedef struct Builder {
    Mongo *mongo;
    List *parameters;
    MongoMeta *meta;
    int next;
    Placed placed[128];
    size_t placed_count;
    // An upsert's update: the values the insert would have written.
    const unsigned char *excluded;
    jmp_buf *fail;
    char *failure;
    // The values of the row being inserted, released when it fails.
    String *inserting[64];
    size_t inserting_count;
} Builder;

typedef struct Stages {
    Bson *bson;
    int count;
} Stages;

static _Noreturn void build_fail(Builder *builder, char *message) {
    if (builder->failure == NULL) {
        builder->failure = message;
    } else {
        free(message);
    }
    destrier_longjmp(*builder->fail, 1);
}

static const char *stage_key(Stages *stages, char out[16]) {
    return bson_index(stages->count++, out);
}

static bool emit(Builder *builder, Scope *scope, Node *node, Bson *bson, const char *key);
static bool nullable_of(Builder *builder, Scope *scope, Node *node);

static void emit_literal_value(Bson *bson, const char *key, const String *value) {
    bson_document(bson, key);
    bson_parameter(bson, "$literal", value);
    bson_close(bson);
}

static String *builder_parameter(Builder *builder, Node *node) {
    String *value = mongo_parameter(builder->parameters, node->integer);
    if (value == NULL) {
        build_fail(builder, text_format("no value is given for $%" PRId64, node->integer));
    }
    return value;
}

// A value known before the statement runs (a parameter or literal), as
// the runtime's tagged text; NULL for others. Freed by the caller.
static String *constant_of(Builder *builder, Node *node) {
    char digits[48];
    switch (node->kind) {
    case N_PARAMETER: {
        String *value = builder_parameter(builder, node);
        destrier_retain(value);
        return value;
    }
    case N_TEXT:
        return tagged_c('t', node->name);
    case N_INTEGER:
        snprintf(digits, sizeof digits, "%" PRId64, node->integer);
        return tagged_c('i', digits);
    case N_REAL:
        snprintf(digits, sizeof digits, "%.17g", node->real);
        return tagged_c('r', digits);
    case N_TRUE:
        return tagged_c('b', "1");
    case N_FALSE:
        return tagged_c('b', "0");
    case N_NULL:
        return tagged_c('n', "");
    case N_NEGATE: {
        Node *inner = node->items[0];
        if (inner->kind == N_INTEGER) {
            snprintf(digits, sizeof digits, "%" PRId64, -inner->integer);
            return tagged_c('i', digits);
        }
        if (inner->kind == N_REAL) {
            snprintf(digits, sizeof digits, "%.17g", -inner->real);
            return tagged_c('r', digits);
        }
        return NULL;
    }
    default:
        return NULL;
    }
}

// The table (or alias) a column belongs to, found from `scope` out;
// `*local` when it is a row of `scope` itself.
static ScopeItem *locate(Builder *builder, Scope *scope, Node *column, bool *local) {
    const char *name = column->name;
    for (Scope *level = scope; level != NULL; level = level->outer) {
        ScopeItem *found = NULL;
        for (size_t index = 0; index < level->count && found == NULL; index++) {
            ScopeItem *item = &level->items[index];
            if (column->table != NULL) {
                if (strcmp(item->alias, column->table) == 0) {
                    found = item;
                }
            } else if (level == scope &&
                       (meta_column(item->table, name) != NULL ||
                        (strcmp(name, "id") == 0 && item->table != NULL))) {
                found = item;
            }
        }
        if (found == NULL && column->table == NULL && level == scope && level->count > 0) {
            found = &level->items[0];
        }
        if (found != NULL) {
            *local = level == scope;
            return found;
        }
    }
    build_fail(builder, text_format("MongoDB cannot run this statement: no table has the column "
                                    "%s%s%s",
                                    column->table != NULL ? column->table : "",
                                    column->table != NULL ? "." : "", name));
}

// Where a column is: its path and whether it may be null (or missing).
static bool resolve(Builder *builder, Scope *scope, Node *column, Text *path) {
    bool local = false;
    ScopeItem *found = locate(builder, scope, column, &local);
    const char *name = column->name;
    char prefix[32];
    if (local && scope->root) {
        snprintf(prefix, sizeof prefix, "$");
    } else if (local) {
        snprintf(prefix, sizeof prefix, "$a%d.", found->number);
    } else {
        snprintf(prefix, sizeof prefix, "$$v%d.", found->number);
    }
    text_add_c(path, prefix);
    text_add_c(path, found->inner != NULL ? name : field_of(name));
    if (found->nullable || found->inner != NULL) {
        return true;
    }
    if (strcmp(name, "id") == 0) {
        return false;
    }
    MetaColumn *meta = meta_column(found->table, name);
    return meta == NULL || meta->optional;
}

static Placed *placed_find(Builder *builder, Node *node) {
    for (size_t index = 0; index < builder->placed_count; index++) {
        if (builder->placed[index].node == node) {
            return &builder->placed[index];
        }
    }
    build_fail(builder, copy_text("a subquery was not placed before its use"));
}

// `{"$let": {"vars": {x: first, y: second}, "in": ...`, left open at `in`.
static void let_open(Builder *builder, Scope *scope, Bson *bson, const char *key,
                     Node *first, Node *second) {
    bson_document(bson, key);
    bson_document(bson, "$let");
    bson_document(bson, "vars");
    emit(builder, scope, first, bson, "x");
    if (second != NULL) {
        emit(builder, scope, second, bson, "y");
    }
    bson_close(bson);
}

static void let_close(Bson *bson) {
    bson_close(bson);
    bson_close(bson);
}

// `{"$eq": [path, value]}` for a variable.
static void is_value(Bson *bson, const char *key, const char *variable, int value) {
    bson_document(bson, key);
    bson_array(bson, "$eq");
    bson_string(bson, "0", variable);
    if (value < 0) {
        bson_null(bson, "1");
    } else {
        bson_bool(bson, "1", value != 0);
    }
    bson_close(bson);
    bson_close(bson);
}

// The LIKE pattern of `node` (a parameter or literal, maybe in lower())
// as a regular expression.
static char *like_regex(Builder *builder, Node *pattern, bool *ignore_case) {
    if (pattern->kind == N_CALL && strcmp(pattern->name, "lower") == 0 && pattern->count == 1) {
        *ignore_case = true;
        pattern = pattern->items[0];
    }
    String *value = constant_of(builder, pattern);
    if (value == NULL || value->bytes[0] == 'n') {
        if (value != NULL) {
            destrier_release(value);
        }
        return NULL;
    }
    Text regex = {0};
    text_add_c(&regex, "\\A");
    const char *text = value->bytes + 1;
    for (size_t index = 0; text[index] != '\0'; index++) {
        char letter = text[index];
        if (letter == '\\' && text[index + 1] != '\0') {
            letter = text[++index];
            if (strchr(".^$*+?()[]{}|\\/-", letter) != NULL) {
                text_add_c(&regex, "\\");
            }
            text_add(&regex, &letter, 1);
        } else if (letter == '%') {
            text_add_c(&regex, ".*");
        } else if (letter == '_') {
            text_add_c(&regex, ".");
        } else {
            if (strchr(".^$*+?()[]{}|\\/-", letter) != NULL) {
                text_add_c(&regex, "\\");
            }
            text_add(&regex, &letter, 1);
        }
    }
    text_add_c(&regex, "\\z");
    destrier_release(value);
    return regex.bytes;
}

static bool is_aggregate(Node *node) {
    return node->kind == N_CALL &&
           (strcmp(node->name, "count") == 0 || strcmp(node->name, "min") == 0 ||
            strcmp(node->name, "max") == 0 || strcmp(node->name, "sum") == 0 ||
            strcmp(node->name, "avg") == 0);
}

// Three-valued AND and OR of two conditions.
static void logic(Builder *builder, Scope *scope, Node *node, Bson *bson, const char *key,
                  bool both) {
    if (!nullable_of(builder, scope, node)) {
        bson_document(bson, key);
        bson_array(bson, both ? "$and" : "$or");
        emit(builder, scope, node->items[0], bson, "0");
        emit(builder, scope, node->items[1], bson, "1");
        bson_close(bson);
        bson_close(bson);
        return;
    }
    // AND: false when either is false; true when both are; else null.
    let_open(builder, scope, bson, key, node->items[0], node->items[1]);
    bson_document(bson, "in");
    bson_array(bson, "$cond");
    bson_document(bson, "0");
    bson_array(bson, both ? "$or" : "$or");
    is_value(bson, "0", "$$x", both ? 0 : 1);
    is_value(bson, "1", "$$y", both ? 0 : 1);
    bson_close(bson);
    bson_close(bson);
    bson_bool(bson, "1", !both);
    bson_document(bson, "2");
    bson_array(bson, "$cond");
    bson_document(bson, "0");
    bson_array(bson, "$and");
    is_value(bson, "0", "$$x", both ? 1 : 0);
    is_value(bson, "1", "$$y", both ? 1 : 0);
    bson_close(bson);
    bson_close(bson);
    bson_bool(bson, "1", both);
    bson_null(bson, "2");
    bson_close(bson);
    bson_close(bson);
    bson_close(bson);
    bson_close(bson);
    let_close(bson);
}

// The opposite of a condition written under `inner`'s key.
static void negation_open(Bson *bson, const char *key) {
    bson_document(bson, key);
    bson_document(bson, "$let");
    bson_document(bson, "vars");
}

static void negation_close(Bson *bson) {
    bson_close(bson);  // vars
    bson_document(bson, "in");
    bson_array(bson, "$cond");
    is_value(bson, "0", "$$x", -1);
    bson_null(bson, "1");
    bson_document(bson, "2");
    bson_array(bson, "$not");
    bson_string(bson, "0", "$$x");
    bson_close(bson);
    bson_close(bson);
    bson_close(bson);
    bson_close(bson);
    let_close(bson);
}

// `value IN (array)`: the array is the items, a subquery's values run
// before (`array`), or a lookup's field.
static void membership(Builder *builder, Scope *scope, Node *value, Bson *bson, const char *key,
                       const unsigned char *array, Node **items, size_t count, const char *field,
                       bool negated) {
    if (negated) {
        negation_open(bson, key);
        key = "x";
    }
    bson_document(bson, key);
    bson_document(bson, "$let");
    bson_document(bson, "vars");
    emit(builder, scope, value, bson, "x");
    if (array != NULL) {
        bson_document(bson, "a");
        bson_value(bson, "$literal", 0x04, array, bson_read_32(array));
        bson_close(bson);
    } else if (items != NULL) {
        bson_array(bson, "a");
        for (size_t index = 0; index < count; index++) {
            char item[16];
            emit(builder, scope, items[index], bson, bson_index((int)index, item));
        }
        bson_close(bson);
    } else {
        bson_string(bson, "a", field);
    }
    bson_close(bson);  // vars
    // null when the value is; true when found; null when the list holds
    // null; else false.
    bson_document(bson, "in");
    bson_array(bson, "$cond");
    is_value(bson, "0", "$$x", -1);
    bson_null(bson, "1");
    bson_document(bson, "2");
    bson_array(bson, "$cond");
    bson_document(bson, "0");
    bson_array(bson, "$in");
    bson_string(bson, "0", "$$x");
    bson_string(bson, "1", "$$a");
    bson_close(bson);
    bson_close(bson);
    bson_bool(bson, "1", true);
    bson_document(bson, "2");
    bson_array(bson, "$cond");
    bson_document(bson, "0");
    bson_array(bson, "$in");
    bson_null(bson, "0");
    bson_string(bson, "1", "$$a");
    bson_close(bson);
    bson_close(bson);
    bson_null(bson, "1");
    bson_bool(bson, "2", false);
    bson_close(bson);  // the inner $cond
    bson_close(bson);  // "2"
    bson_close(bson);  // the middle $cond
    bson_close(bson);  // "2"
    bson_close(bson);  // the outer $cond
    bson_close(bson);  // in
    let_close(bson);
    if (negated) {
        negation_close(bson);
    }
}

// Whether `node`'s value may be null.
static bool nullable_of(Builder *builder, Scope *scope, Node *node) {
    switch (node->kind) {
    case N_PARAMETER:
        return builder_parameter(builder, node)->bytes[0] == 'n';
    case N_NULL:
        return true;
    case N_TEXT:
    case N_INTEGER:
    case N_REAL:
    case N_TRUE:
    case N_FALSE:
    case N_IS_NULL:
    case N_EXISTS:
        return false;
    case N_COLUMN: {
        Text path = {0};
        bool nullable = resolve(builder, scope, node, &path);
        free(path.bytes);
        return nullable;
    }
    case N_EXCLUDED: {
        BsonIter found;
        return builder->excluded == NULL ||
               !bson_find(builder->excluded, field_of(node->name), &found) ||
               found.type == 0x0A;
    }
    case N_CALL:
        if (strcmp(node->name, "coalesce") == 0 && node->count > 0) {
            return nullable_of(builder, scope, node->items[node->count - 1]);
        }
        if (strcmp(node->name, "destrier_nearest") == 0) {
            return false;
        }
        if ((strcmp(node->name, "lower") == 0 || strcmp(node->name, "upper") == 0) &&
            node->count == 1) {
            return nullable_of(builder, scope, node->items[0]);
        }
        return true;
    case N_ARITHMETIC:
        if (node->operator == '/') {
            return true;
        }
        return nullable_of(builder, scope, node->items[0]) ||
               nullable_of(builder, scope, node->items[1]);
    case N_NEGATE:
    case N_NOT:
        return nullable_of(builder, scope, node->items[0]);
    case N_AND:
    case N_OR:
    case N_COMPARE:
        return nullable_of(builder, scope, node->items[0]) ||
               nullable_of(builder, scope, node->items[1]);
    case N_LIKE:
        return true;
    case N_IN_LIST:
        for (size_t index = 0; index < node->count; index++) {
            if (nullable_of(builder, scope, node->items[index])) {
                return true;
            }
        }
        return false;
    default:
        return true;
    }
}

// Writes `node` as an aggregation expression under `key`; gives whether
// its value may be null.
static bool emit(Builder *builder, Scope *scope, Node *node, Bson *bson, const char *key) {
    switch (node->kind) {
    case N_PARAMETER: {
        String *value = builder_parameter(builder, node);
        emit_literal_value(bson, key, value);
        return value->bytes[0] == 'n';
    }
    case N_TEXT:
    case N_INTEGER:
    case N_REAL:
    case N_TRUE:
    case N_FALSE:
    case N_NULL: {
        String *value = constant_of(builder, node);
        emit_literal_value(bson, key, value);
        destrier_release(value);
        return node->kind == N_NULL;
    }
    case N_COLUMN: {
        Text path = {0};
        bool nullable = resolve(builder, scope, node, &path);
        if (nullable) {
            bson_document(bson, key);
            bson_array(bson, "$ifNull");
            bson_string(bson, "0", path.bytes);
            bson_null(bson, "1");
            bson_close(bson);
            bson_close(bson);
        } else {
            bson_string(bson, key, path.bytes);
        }
        free(path.bytes);
        return nullable;
    }
    case N_EXCLUDED: {
        BsonIter found;
        if (builder->excluded == NULL ||
            !bson_find(builder->excluded, field_of(node->name), &found)) {
            bson_document(bson, key);
            bson_null(bson, "$literal");
            bson_close(bson);
            return true;
        }
        bson_document(bson, key);
        bson_value(bson, "$literal", found.type, found.value, found.length);
        bson_close(bson);
        return found.type == 0x0A;
    }
    case N_NEGATE: {
        String *value = constant_of(builder, node);
        if (value != NULL) {
            emit_literal_value(bson, key, value);
            destrier_release(value);
            return false;
        }
        bson_document(bson, key);
        bson_array(bson, "$subtract");
        bson_int32(bson, "0", 0);
        bool nullable = emit(builder, scope, node->items[0], bson, "1");
        bson_close(bson);
        bson_close(bson);
        return nullable;
    }
    case N_ARITHMETIC: {
        const char *operator = node->operator == '+'   ? "$add"
                               : node->operator == '-' ? "$subtract"
                               : node->operator == '*' ? "$multiply"
                               : node->operator == '|' ? "$concat"
                                                       : NULL;
        if (operator != NULL) {
            bson_document(bson, key);
            bson_array(bson, operator);
            bool nullable = emit(builder, scope, node->items[0], bson, "0");
            nullable |= emit(builder, scope, node->items[1], bson, "1");
            bson_close(bson);
            bson_close(bson);
            return nullable;
        }
        // Division: whole when both are whole numbers, as in SQL.
        let_open(builder, scope, bson, key, node->items[0], node->items[1]);
        bson_document(bson, "in");
        bson_array(bson, "$cond");
        bson_document(bson, "0");
        bson_array(bson, "$and");
        for (int side = 0; side < 2; side++) {
            char item[16];
            bson_document(bson, bson_index(side, item));
            bson_array(bson, "$in");
            bson_document(bson, "0");
            bson_string(bson, "$type", side == 0 ? "$$x" : "$$y");
            bson_close(bson);
            bson_array(bson, "1");
            bson_string(bson, "0", "int");
            bson_string(bson, "1", "long");
            bson_close(bson);
            bson_close(bson);
            bson_close(bson);
        }
        bson_close(bson);
        bson_close(bson);
        bson_document(bson, "1");
        bson_document(bson, "$toLong");
        bson_document(bson, "$trunc");
        bson_array(bson, "$divide");
        bson_string(bson, "0", "$$x");
        bson_string(bson, "1", "$$y");
        bson_close(bson);
        bson_close(bson);
        bson_close(bson);
        bson_close(bson);
        bson_document(bson, "2");
        bson_array(bson, "$divide");
        bson_string(bson, "0", "$$x");
        bson_string(bson, "1", "$$y");
        bson_close(bson);
        bson_close(bson);
        bson_close(bson);
        bson_close(bson);
        let_close(bson);
        return true;
    }
    case N_AND:
    case N_OR:
        logic(builder, scope, node, bson, key, node->kind == N_AND);
        return true;
    case N_NOT: {
        if (!nullable_of(builder, scope, node->items[0])) {
            bson_document(bson, key);
            bson_array(bson, "$not");
            emit(builder, scope, node->items[0], bson, "0");
            bson_close(bson);
            bson_close(bson);
            return false;
        }
        negation_open(bson, key);
        emit(builder, scope, node->items[0], bson, "x");
        negation_close(bson);
        return true;
    }
    case N_COMPARE: {
        const char *operator = node->operator == '='   ? "$eq"
                               : node->operator == '!' ? "$ne"
                               : node->operator == '<' ? "$lt"
                               : node->operator == 'l' ? "$lte"
                               : node->operator == '>' ? "$gt"
                                                       : "$gte";
        if (!nullable_of(builder, scope, node)) {
            bson_document(bson, key);
            bson_array(bson, operator);
            emit(builder, scope, node->items[0], bson, "0");
            emit(builder, scope, node->items[1], bson, "1");
            bson_close(bson);
            bson_close(bson);
            return false;
        }
        let_open(builder, scope, bson, key, node->items[0], node->items[1]);
        bson_document(bson, "in");
        bson_array(bson, "$cond");
        bson_document(bson, "0");
        bson_array(bson, "$or");
        is_value(bson, "0", "$$x", -1);
        is_value(bson, "1", "$$y", -1);
        bson_close(bson);
        bson_close(bson);
        bson_null(bson, "1");
        bson_document(bson, "2");
        bson_array(bson, operator);
        bson_string(bson, "0", "$$x");
        bson_string(bson, "1", "$$y");
        bson_close(bson);
        bson_close(bson);
        bson_close(bson);
        bson_close(bson);
        let_close(bson);
        return true;
    }
    case N_IS_NULL:
        bson_document(bson, key);
        bson_array(bson, node->negated ? "$ne" : "$eq");
        emit(builder, scope, node->items[0], bson, "0");
        bson_null(bson, "1");
        bson_close(bson);
        bson_close(bson);
        return false;
    case N_LIKE: {
        bool ignore_case = false;
        Node *value = node->items[0];
        char *regex = like_regex(builder, node->items[1], &ignore_case);
        if (regex == NULL) {
            build_fail(builder, copy_text("MongoDB matches a pattern only when it is a value of "
                                          "the program"));
        }
        if (value->kind == N_CALL && strcmp(value->name, "lower") == 0 && value->count == 1) {
            value = value->items[0];
            ignore_case = true;
        }
        let_open(builder, scope, bson, key, value, NULL);
        bson_document(bson, "in");
        bson_array(bson, "$cond");
        is_value(bson, "0", "$$x", -1);
        bson_null(bson, "1");
        bson_document(bson, "2");
        bson_document(bson, "$regexMatch");
        bson_string(bson, "input", "$$x");
        bson_string(bson, "regex", regex);
        bson_string(bson, "options", ignore_case ? "si" : "s");
        bson_close(bson);
        bson_close(bson);
        bson_close(bson);
        bson_close(bson);
        let_close(bson);
        free(regex);
        return true;
    }
    case N_IN_LIST:
        if (!nullable_of(builder, scope, node)) {
            if (node->negated) {
                bson_document(bson, key);
                bson_array(bson, "$not");
                key = "0";
            }
            bson_document(bson, key);
            bson_array(bson, "$in");
            emit(builder, scope, node->items[0], bson, "0");
            bson_array(bson, "1");
            for (size_t index = 1; index < node->count; index++) {
                char item[16];
                emit(builder, scope, node->items[index], bson, bson_index((int)index - 1, item));
            }
            bson_close(bson);
            bson_close(bson);
            bson_close(bson);
            if (node->negated) {
                bson_close(bson);
                bson_close(bson);
            }
            return false;
        }
        membership(builder, scope, node->items[0], bson, key, NULL, node->items + 1,
                   node->count - 1, NULL, node->negated);
        return true;
    case N_IN_SELECT: {
        Placed *placed = placed_find(builder, node);
        char field[32];
        snprintf(field, sizeof field, "$s%d.v", placed->number);
        if (placed->values != NULL) {
            membership(builder, scope, node->items[0], bson, key, placed->values, NULL, 0, NULL,
                       node->negated);
        } else {
            membership(builder, scope, node->items[0], bson, key, NULL, NULL, 0, field,
                       node->negated);
        }
        return true;
    }
    case N_EXISTS: {
        Placed *placed = placed_find(builder, node);
        if (placed->values != NULL) {
            BsonIter iter;
            bson_iter_start(&iter, placed->values);
            bool any = bson_next(&iter);
            bson_bool(bson, key, any != node->negated);
            return false;
        }
        char field[32];
        snprintf(field, sizeof field, "$s%d", placed->number);
        bson_document(bson, key);
        bson_array(bson, node->negated ? "$eq" : "$gt");
        bson_document(bson, "0");
        bson_string(bson, "$size", field);
        bson_close(bson);
        bson_int32(bson, "1", 0);
        bson_close(bson);
        bson_close(bson);
        return false;
    }
    case N_SELECT: {
        Placed *placed = placed_find(builder, node);
        if (placed->values != NULL) {
            BsonIter iter;
            bson_iter_start(&iter, placed->values);
            bson_document(bson, key);
            if (bson_next(&iter)) {
                bson_value(bson, "$literal", iter.type, iter.value, iter.length);
            } else {
                bson_null(bson, "$literal");
            }
            bson_close(bson);
            return true;
        }
        char field[32];
        snprintf(field, sizeof field, "$s%d.v", placed->number);
        bson_document(bson, key);
        bson_array(bson, "$ifNull");
        bson_document(bson, "0");
        bson_array(bson, "$arrayElemAt");
        bson_string(bson, "0", field);
        bson_int32(bson, "1", 0);
        bson_close(bson);
        bson_close(bson);
        bson_null(bson, "1");
        bson_close(bson);
        bson_close(bson);
        return true;
    }
    case N_CALL: {
        if (strcmp(node->name, "coalesce") == 0 && node->count > 0) {
            if (node->count == 1) {
                return emit(builder, scope, node->items[0], bson, key);
            }
            bson_document(bson, key);
            bson_array(bson, "$ifNull");
            bool nullable = true;
            for (size_t index = 0; index < node->count; index++) {
                char item[16];
                nullable = emit(builder, scope, node->items[index], bson,
                                bson_index((int)index, item));
            }
            bson_close(bson);
            bson_close(bson);
            return nullable;
        }
        if ((strcmp(node->name, "lower") == 0 || strcmp(node->name, "upper") == 0) &&
            node->count == 1) {
            let_open(builder, scope, bson, key, node->items[0], NULL);
            bson_document(bson, "in");
            bson_array(bson, "$cond");
            is_value(bson, "0", "$$x", -1);
            bson_null(bson, "1");
            bson_document(bson, "2");
            bson_string(bson, node->name[0] == 'l' ? "$toLower" : "$toUpper", "$$x");
            bson_close(bson);
            bson_close(bson);
            bson_close(bson);
            let_close(bson);
            return true;
        }
        if (strcmp(node->name, "destrier_nearest") == 0 && node->count == 1) {
            // Among the rows a vector index proposes (vectors.c).
            bson_document(bson, key);
            bson_array(bson, "$in");
            emit(builder, scope, node->items[0], bson, "0");
            bson_array(bson, "1");
            char item[16];
            for (size_t at = 0; at < vector_nearest_count; at++) {
                bson_int64(bson, bson_index((int)at, item), vector_nearest[at]);
            }
            bson_close(bson);
            bson_close(bson);
            bson_close(bson);
            return false;
        }
        if (strcmp(node->name, "destrier_vector_distance") == 0 && node->count == 3) {
            String *kind = constant_of(builder, node->items[2]);
            char which = kind != NULL ? kind->bytes[1] : 'c';
            if (kind != NULL) {
                destrier_release(kind);
            }
            // |y|², worked out here when the second vector is known before
            // the statement runs (the vector searched for, usually).
            char norm[48] = "";
            String *known = constant_of(builder, node->items[1]);
            if (known != NULL) {
                double *numbers = NULL;
                int64_t size = known->length > 0 && known->bytes[0] == 'v'
                                   ? vector_numbers(known->bytes + 1, (size_t)known->length - 1,
                                                    &numbers)
                                   : -1;
                if (size >= 0) {
                    double squares = 0;
                    for (int64_t index = 0; index < size; index++) {
                        squares += numbers[index] * numbers[index];
                    }
                    snprintf(norm, sizeof norm, "%.17g", squares);
                }
                free(numbers);
                destrier_release(known);
            }
            // One `$sum` of a `$map` for each sum the distance needs (MongoDB
            // runs these several times faster than `$reduce` adding one
            // number at a time), null unless both are arrays of one length.
#define VECTOR_DOT                                                                         \
    "{\"$sum\":{\"$map\":{\"input\":{\"$range\":[0,{\"$size\":\"$$x\"}]},\"in\":{\"$multiply\":" \
    "[{\"$arrayElemAt\":[\"$$x\",\"$$this\"]},{\"$arrayElemAt\":[\"$$y\",\"$$this\"]}]}}}}"
#define VECTOR_SQUARES(v)                                                                   \
    "{\"$sum\":{\"$map\":{\"input\":\"" v "\",\"as\":\"v\",\"in\":{\"$multiply\":[\"$$v\","  \
    "\"$$v\"]}}}}"
            Text json = {0};
            text_add_c(&json, "{\"$cond\":[{\"$and\":[{\"$isArray\":\"$$x\"},{\"$isArray\":\"$$y\"},"
                              "{\"$eq\":[{\"$size\":\"$$x\"},{\"$size\":\"$$y\"}]}]},");
            if (which == 'l') {
                text_add_c(&json,
                           "{\"$sqrt\":{\"$sum\":{\"$map\":{\"input\":{\"$range\":[0,{\"$size\":"
                           "\"$$x\"}]},\"in\":{\"$let\":{\"vars\":{\"t\":{\"$subtract\":[{"
                           "\"$arrayElemAt\":[\"$$x\",\"$$this\"]},{\"$arrayElemAt\":[\"$$y\","
                           "\"$$this\"]}]}},\"in\":{\"$multiply\":[\"$$t\",\"$$t\"]}}}}}}}");
            } else if (which == 'i') {
                text_add_c(&json, "{\"$subtract\":[0," VECTOR_DOT "]}");
            } else {
                text_add_c(&json, "{\"$let\":{\"vars\":{\"d\":" VECTOR_DOT
                                  ",\"p\":" VECTOR_SQUARES("$$x") ",\"q\":");
                text_add_c(&json, norm[0] != '\0' ? norm : VECTOR_SQUARES("$$y"));
                text_add_c(&json, "},\"in\":{\"$cond\":[{\"$or\":[{\"$eq\":[\"$$p\",0]},{\"$eq\":"
                                  "[\"$$q\",0]}]},null,{\"$subtract\":[1,{\"$divide\":[\"$$d\","
                                  "{\"$multiply\":[{\"$sqrt\":\"$$p\"},{\"$sqrt\":\"$$q\"}]}]}]}]}}}");
            }
#undef VECTOR_DOT
#undef VECTOR_SQUARES
            text_add_c(&json, ",null]}");
            text_add(&json, "", 1);
            let_open(builder, scope, bson, key, node->items[0], node->items[1]);
            MjsonReader reader = {json.bytes, NULL, NULL};
            mjson_read_value(&reader, bson, "in");
            free(json.bytes);
            if (reader.failure != NULL) {
                build_fail(builder, reader.failure);
            }
            let_close(bson);
            return true;
        }
        build_fail(builder, text_format("MongoDB cannot run the function %s here", node->name));
    }
    case N_STAR:
    default:
        build_fail(builder, copy_text("MongoDB cannot run this statement: an unexpected value"));
    }
}

// ----- Building and running pipelines -----------------------------------------------------

typedef struct Names {
    const char *items[64];
    size_t count;
} Names;

static void defines_of(Select *select, Names *names);

static void node_defines(Node *node, Names *names) {
    if (node == NULL) {
        return;
    }
    if (node->select != NULL) {
        defines_of(node->select, names);
    }
    for (size_t index = 0; index < node->count; index++) {
        node_defines(node->items[index], names);
    }
}

// The aliases a select (and every select inside it) defines.
static void defines_of(Select *select, Names *names) {
    if (select->has_from) {
        if (names->count < 64) {
            names->items[names->count++] = select->from.alias;
        }
        if (select->from.select != NULL) {
            defines_of(select->from.select, names);
        }
    }
    for (size_t index = 0; index < select->join_count; index++) {
        if (names->count < 64) {
            names->items[names->count++] = select->joins[index].source.alias;
        }
        if (select->joins[index].source.select != NULL) {
            defines_of(select->joins[index].source.select, names);
        }
        node_defines(select->joins[index].on, names);
    }
    for (size_t index = 0; index < select->column_count; index++) {
        node_defines(select->columns[index], names);
    }
    node_defines(select->where, names);
    for (size_t index = 0; index < select->order_count; index++) {
        node_defines(select->order[index].value, names);
    }
}

static bool refers_outside(Node *node, Names *names);

static bool select_refers_outside(Select *select, Names *names) {
    if (select->from.select != NULL && select_refers_outside(select->from.select, names)) {
        return true;
    }
    for (size_t index = 0; index < select->join_count; index++) {
        if (refers_outside(select->joins[index].on, names) ||
            (select->joins[index].source.select != NULL &&
             select_refers_outside(select->joins[index].source.select, names))) {
            return true;
        }
    }
    for (size_t index = 0; index < select->column_count; index++) {
        if (refers_outside(select->columns[index], names)) {
            return true;
        }
    }
    for (size_t index = 0; index < select->order_count; index++) {
        if (refers_outside(select->order[index].value, names)) {
            return true;
        }
    }
    return refers_outside(select->where, names);
}

static bool refers_outside(Node *node, Names *names) {
    if (node == NULL) {
        return false;
    }
    if (node->kind == N_COLUMN && node->table != NULL) {
        for (size_t index = 0; index < names->count; index++) {
            if (strcmp(names->items[index], node->table) == 0) {
                return false;
            }
        }
        return true;
    }
    if (node->select != NULL && select_refers_outside(node->select, names)) {
        return true;
    }
    for (size_t index = 0; index < node->count; index++) {
        if (refers_outside(node->items[index], names)) {
            return true;
        }
    }
    return false;
}

// Whether a subquery reads a row of the query around it.
static bool correlated(Select *select) {
    Names names = {0};
    defines_of(select, &names);
    return select_refers_outside(select, &names);
}

static const char *build_select(Builder *builder, Select *select, Scope *outer, Stages *stages,
                                char mode);
static void run_values(Builder *builder, Select *select, Bson *values, int64_t most);

static void place(Builder *builder, Scope *scope, Node *node, Stages *stages);

static void place_select(Builder *builder, Scope *scope, Node *node, Stages *stages) {
    if (builder->placed_count == sizeof builder->placed / sizeof *builder->placed) {
        build_fail(builder, copy_text("MongoDB cannot run a statement with this many subqueries"));
    }
    Placed *placed = &builder->placed[builder->placed_count++];
    placed->node = node;
    placed->number = builder->next++;
    placed->values = NULL;
    int64_t most = node->kind == N_IN_SELECT ? -1 : 1;
    bool reads_outer = correlated(node->select);
    if (reads_outer && stages == NULL) {
        build_fail(builder, copy_text("MongoDB cannot run a subquery that reads the row it "
                                      "changes"));
    }
    if (!reads_outer) {
        // Run once, before: its values go into the statement.
        Bson values = {0};
        bson_open(&values);
        run_values(builder, node->select, &values, most);
        bson_close(&values);
        placed->values = (unsigned char *)values.text.bytes;
        return;
    }
    char item[16];
    Bson *bson = stages->bson;
    bson_document(bson, stage_key(stages, item));
    bson_document(bson, "$lookup");
    bson_document(bson, "let");
    for (Scope *level = scope; level != NULL; level = level->outer) {
        for (size_t index = 0; index < level->count; index++) {
            char name[16];
            char path[24];
            snprintf(name, sizeof name, "v%d", level->items[index].number);
            if (level != scope) {
                snprintf(path, sizeof path, "$$v%d", level->items[index].number);
            } else if (scope->root) {
                snprintf(path, sizeof path, "$$ROOT");
            } else {
                snprintf(path, sizeof path, "$a%d", level->items[index].number);
            }
            bson_string(bson, name, path);
        }
    }
    bson_close(bson);
    bson_array(bson, "pipeline");
    Stages inner = {bson, 0};
    const char *collection = build_select(builder, node->select, scope, &inner, 'v');
    if (most > 0) {
        bson_document(bson, stage_key(&inner, item));
        bson_int32(bson, "$limit", (int32_t)most);
        bson_close(bson);
    }
    bson_close(bson);
    if (collection != NULL) {
        bson_string(bson, "from", collection);
    }
    char as[16];
    snprintf(as, sizeof as, "s%d", placed->number);
    bson_string(bson, "as", as);
    bson_close(bson);
    bson_close(bson);
}

// Places the subqueries of `node` (not those inside them, which their own
// pipelines place): as lookups into `stages`, or run before.
static void place(Builder *builder, Scope *scope, Node *node, Stages *stages) {
    if (node == NULL) {
        return;
    }
    if (node->kind == N_IN_SELECT || node->kind == N_EXISTS || node->kind == N_SELECT) {
        place_select(builder, scope, node, stages);
    }
    for (size_t index = 0; index < node->count; index++) {
        place(builder, scope, node->items[index], stages);
    }
}

static void match_stage(Builder *builder, Scope *scope, Node *condition, Stages *stages) {
    place(builder, scope, condition, stages);
    char item[16];
    Bson *bson = stages->bson;
    bson_document(bson, stage_key(stages, item));
    bson_document(bson, "$match");
    emit(builder, scope, condition, bson, "$expr");
    bson_close(bson);
    bson_close(bson);
}

// A part of a condition as a filter reads it: `COALESCE(x IN (...),
// FALSE)` (a list given by the program, `ids.contains(User.id)`) keeps
// the same rows as `x IN (...)`, since a row whose condition is none is
// left out as one whose condition is false.
static Node *filtered(Node *condition) {
    if (condition != NULL && condition->kind == N_CALL &&
        strcmp(condition->name, "coalesce") == 0 && condition->count == 2 &&
        condition->items[0]->kind == N_IN_LIST && !condition->items[0]->negated &&
        condition->items[1]->kind == N_FALSE) {
        return condition->items[0];
    }
    return condition;
}

// Matches a table's own documents first, where an index can find them:
// each `column = value` (and `column IN (values)`) of the condition's
// conjunction, for a column of `alias` and a value known now; and each
// `column = outer column` in a lookup.
static void index_prefix(Builder *builder, Scope *outer, const char *alias, MetaTable *table,
                         Node *condition, Stages *stages) {
    if (condition == NULL) {
        return;
    }
    if (condition->kind == N_AND) {
        index_prefix(builder, outer, alias, table, condition->items[0], stages);
        index_prefix(builder, outer, alias, table, condition->items[1], stages);
        return;
    }
    if (condition->kind == N_CALL && strcmp(condition->name, "destrier_nearest") == 0 &&
        condition->count == 1 && condition->items[0]->kind == N_COLUMN &&
        (condition->items[0]->table == NULL || strcmp(condition->items[0]->table, alias) == 0)) {
        // The rows a vector index proposes (vectors.c), by id.
        char item[16];
        Bson *bson = stages->bson;
        bson_document(bson, stage_key(stages, item));
        bson_document(bson, "$match");
        bson_document(bson, field_of(condition->items[0]->name));
        bson_array(bson, "$in");
        for (size_t at = 0; at < vector_nearest_count; at++) {
            bson_int64(bson, bson_index((int)at, item), vector_nearest[at]);
        }
        bson_close(bson);
        bson_close(bson);
        bson_close(bson);
        bson_close(bson);
        return;
    }
    condition = filtered(condition);
    bool equal = condition->kind == N_COMPARE && condition->operator == '=';
    bool listed = condition->kind == N_IN_LIST && !condition->negated;
    if (!equal && !listed) {
        return;
    }
    Node *column = condition->items[0];
    Node *other = condition->count > 1 ? condition->items[1] : NULL;
    if (equal && column->kind != N_COLUMN && other != NULL && other->kind == N_COLUMN) {
        Node *swap = column;
        column = other;
        other = swap;
    }
    if (column->kind != N_COLUMN ||
        (column->table != NULL ? strcmp(column->table, alias) != 0
                               : (table != NULL && meta_column(table, column->name) == NULL &&
                                  strcmp(column->name, "id") != 0))) {
        return;
    }
    char item[16];
    Bson *bson = stages->bson;
    if (listed) {
        // A batch of references reads up to 10,000 ids at once.
        size_t count = condition->count - 1;
        String **values = allocate_bytes((count + 1) * sizeof(String *));
        size_t made = 0;
        bool known = true;
        for (size_t index = 0; index < count && known; index++) {
            values[made] = constant_of(builder, condition->items[index + 1]);
            known = values[made] != NULL && values[made]->bytes[0] != 'n';
            if (values[made] != NULL) {
                made++;
            }
        }
        if (known) {
            bson_document(bson, stage_key(stages, item));
            bson_document(bson, "$match");
            bson_document(bson, field_of(column->name));
            bson_array(bson, "$in");
            for (size_t index = 0; index < made; index++) {
                bson_parameter(bson, bson_index((int)index, item), values[index]);
            }
            bson_close(bson);
            bson_close(bson);
            bson_close(bson);
            bson_close(bson);
        }
        for (size_t index = 0; index < made; index++) {
            destrier_release(values[index]);
        }
        free(values);
        return;
    }
    String *value = constant_of(builder, other);
    if (value != NULL) {
        if (value->bytes[0] != 'n') {
            bson_document(bson, stage_key(stages, item));
            bson_document(bson, "$match");
            bson_parameter(bson, field_of(column->name), value);
            bson_close(bson);
            bson_close(bson);
        }
        destrier_release(value);
        return;
    }
    if (other->kind == N_COLUMN && other->table != NULL && outer != NULL &&
        strcmp(other->table, alias) != 0) {
        // In the lookup, the outer rows are variables.
        bool local = false;
        ScopeItem *found = NULL;
        for (Scope *level = outer; level != NULL && found == NULL; level = level->outer) {
            for (size_t index = 0; index < level->count; index++) {
                if (strcmp(level->items[index].alias, other->table) == 0) {
                    found = &level->items[index];
                    break;
                }
            }
        }
        (void)local;
        if (found == NULL || found->inner != NULL) {
            return;
        }
        char variable[256];
        char field[256];
        snprintf(variable, sizeof variable, "$$v%d.%s", found->number, field_of(other->name));
        snprintf(field, sizeof field, "$%s", field_of(column->name));
        bson_document(bson, stage_key(stages, item));
        bson_document(bson, "$match");
        bson_document(bson, "$expr");
        bson_array(bson, "$eq");
        bson_string(bson, "0", field);
        bson_string(bson, "1", variable);
        bson_close(bson);
        bson_close(bson);
        bson_close(bson);
        bson_close(bson);
    }
}

static bool is_aggregate(Node *node);

// The direction of `_id` after an order's columns, for rows that tie: the
// order they were made in, or the opposite when the order's first column
// goes down. A derived index (the order's columns, then `_id`, see the
// `mongo` backend) read backwards then gives `order_by(score.descending())`
// with no sort, as a SQL database's index read backwards does.
static int32_t tie_direction(Select *select) {
    return select->order_count > 0 && select->order[0].descending ? -1 : 1;
}

// The `$sort` of a query of one collection whose order is of its own
// columns, written on its documents right after the `$match` an index can
// serve, before each becomes a row (`$replaceWith`): there the index (the
// order's columns, then `_id`, see the `mongo` backend) gives them in
// order, and the `$limit` after stops reading once it has its rows; a
// `$sort` after `$replaceWith` read and sorted every matching document.
// The stages after keep the order. False when the order is not of the
// collection's own columns (it is then sorted after the rows are made).
// Whether the `$match` of `index_prefix` is the whole condition: each part
// of its conjunction a column of `alias` (not a vector, which MongoDB would
// match by an element) equal to, or in a list of, values known now.
static bool prefix_covers(Builder *builder, const char *alias, MetaTable *table,
                          Node *condition) {
    if (condition == NULL) {
        return true;
    }
    if (condition->kind == N_AND) {
        return prefix_covers(builder, alias, table, condition->items[0]) &&
               prefix_covers(builder, alias, table, condition->items[1]);
    }
    if (condition->kind == N_CALL && strcmp(condition->name, "destrier_nearest") == 0) {
        // The rows a vector index proposes: `{"_id": {"$in": [...]}}`.
        Node *column = condition->count == 1 ? condition->items[0] : NULL;
        return column != NULL && column->kind == N_COLUMN && strcmp(column->name, "id") == 0 &&
               (column->table == NULL || strcmp(column->table, alias) == 0);
    }
    condition = filtered(condition);
    bool equal = condition->kind == N_COMPARE && condition->operator == '=';
    bool listed = condition->kind == N_IN_LIST && !condition->negated;
    if ((!equal && !listed) || condition->count < 2) {
        return false;
    }
    Node *column = condition->items[0];
    Node *other = condition->items[1];
    if (equal && column->kind != N_COLUMN && other->kind == N_COLUMN) {
        Node *swap = column;
        column = other;
        other = swap;
    }
    if (column->kind != N_COLUMN ||
        (column->table != NULL && strcmp(column->table, alias) != 0)) {
        return false;
    }
    if (strcmp(column->name, "id") != 0) {
        MetaColumn *meta = meta_column(table, column->name);
        if (meta == NULL || meta->kind == 'v') {
            return false;
        }
    }
    for (size_t index = 1; index < condition->count; index++) {
        Node *value = equal ? other : condition->items[index];
        if (value->kind == N_COLUMN) {
            return false;
        }
        String *known = constant_of(builder, value);
        bool usable = known != NULL && known->bytes[0] != 'n';
        if (known != NULL) {
            destrier_release(known);
        }
        if (!usable) {
            return false;
        }
        if (equal) {
            break;
        }
    }
    return true;
}

// The `$sort` of a query of one collection (see below); with `covered`
// (the `$match` before is the whole condition), its `$skip` and `$limit`
// too, so that MongoDB reads no more than it gives. `*paged` says so.
static bool sort_documents(Select *select, MetaTable *table, char mode, Stages *stages,
                           bool covered, bool *paged) {
    bool sorted = select->order_count > 0 || mode == 'c' || select->limit >= 0 ||
                  select->offset > 0;
    if (!sorted || select->join_count > 0 || table == NULL) {
        return false;
    }
    for (size_t index = 0; index < select->column_count; index++) {
        if (is_aggregate(select->columns[index])) {
            return false;
        }
    }
    bool by_id = false;
    for (size_t index = 0; index < select->order_count; index++) {
        Node *value = select->order[index].value;
        if (value->kind != N_COLUMN ||
            (value->table != NULL && strcmp(value->table, select->from.alias) != 0) ||
            (strcmp(value->name, "id") != 0 && meta_column(table, value->name) == NULL)) {
            return false;
        }
        by_id = by_id || strcmp(value->name, "id") == 0;
    }
    char item[16];
    Bson *bson = stages->bson;
    bson_document(bson, stage_key(stages, item));
    bson_document(bson, "$sort");
    for (size_t index = 0; index < select->order_count; index++) {
        const char *field = field_of(select->order[index].value->name);
        // A column named twice sorts by its first place.
        bool again = false;
        for (size_t before = 0; before < index; before++) {
            again = again || strcmp(select->order[before].value->name,
                                    select->order[index].value->name) == 0;
        }
        if (!again) {
            bson_int32(bson, field, select->order[index].descending ? -1 : 1);
        }
    }
    if (!by_id) {
        // Rows that tie, see `tie_direction`.
        bson_int32(bson, "_id", tie_direction(select));
    }
    bson_close(bson);
    bson_close(bson);
    if (covered && select->limit != 0) {
        if (select->offset > 0) {
            bson_document(bson, stage_key(stages, item));
            bson_int64(bson, "$skip", select->offset);
            bson_close(bson);
        }
        if (select->limit > 0) {
            bson_document(bson, stage_key(stages, item));
            bson_int64(bson, "$limit", select->limit);
            bson_close(bson);
        }
        *paged = true;
    }
    return true;
}

static void replace_with_row(Stages *stages, int number) {
    char item[16];
    char field[16];
    Bson *bson = stages->bson;
    bson_document(bson, stage_key(stages, item));
    bson_document(bson, "$replaceWith");
    snprintf(field, sizeof field, "a%d", number);
    bson_string(bson, field, "$$ROOT");
    bson_close(bson);
    bson_close(bson);
}

static void scope_add(Builder *builder, Scope *scope, Source *source, bool nullable, int number) {
    if (scope->count == 16) {
        build_fail(builder, copy_text("MongoDB cannot run a statement with this many tables"));
    }
    ScopeItem *item = &scope->items[scope->count++];
    item->alias = source->alias;
    item->number = number;
    item->table = source->table != NULL ? meta_table(builder->meta, source->table) : NULL;
    item->inner = source->select;
    item->nullable = nullable;
}

// Writes a select's stages; gives the collection it reads (NULL for none).
// `mode`: 'v' projects the first column as `v` (a subquery), 'c' each as
// `c0`, `c1`, ... (a statement's result), 'n' each by its name (a source).
static const char *build_select(Builder *builder, Select *select, Scope *outer, Stages *stages,
                                char mode) {
    Bson *bson = stages->bson;
    char item[16];
    Scope *scope = allocate_bytes(sizeof(Scope));
    memset(scope, 0, sizeof(Scope));
    scope->outer = outer;
    const char *collection = NULL;
    int base = builder->next++;
    // Sorted as the collection's documents, before they become rows.
    bool early_sorted = false;
    // Its `$skip` and `$limit` too.
    bool early_paged = false;
    if (!select->has_from) {
        bson_document(bson, stage_key(stages, item));
        bson_array(bson, "$documents");
        bson_document(bson, "0");
        bson_close(bson);
        bson_close(bson);
        bson_close(bson);
    } else if (select->from.select != NULL) {
        collection = build_select(builder, select->from.select, NULL, stages, 'n');
        replace_with_row(stages, base);
        scope_add(builder, scope, &select->from, false, base);
    } else {
        collection = select->from.table;
        MetaTable *table = meta_table(builder->meta, collection);
        index_prefix(builder, outer, select->from.alias, table, select->where, stages);
        early_sorted =
            sort_documents(select, table, mode, stages,
                           prefix_covers(builder, select->from.alias, table, select->where),
                           &early_paged);
        replace_with_row(stages, base);
        scope_add(builder, scope, &select->from, false, base);
    }
    for (size_t index = 0; index < select->join_count; index++) {
        Join *join = &select->joins[index];
        int number = builder->next++;
        bson_document(bson, stage_key(stages, item));
        bson_document(bson, "$lookup");
        bson_document(bson, "let");
        for (Scope *level = scope; level != NULL; level = level->outer) {
            for (size_t each = 0; each < level->count; each++) {
                char name[16];
                char path[24];
                snprintf(name, sizeof name, "v%d", level->items[each].number);
                snprintf(path, sizeof path, level == scope ? "$a%d" : "$$v%d",
                         level->items[each].number);
                bson_string(bson, name, path);
            }
        }
        bson_close(bson);
        bson_array(bson, "pipeline");
        Stages inner = {bson, 0};
        Scope *joined = allocate_bytes(sizeof(Scope));
        memset(joined, 0, sizeof(Scope));
        joined->outer = scope;
        const char *from = NULL;
        if (join->source.select != NULL) {
            from = build_select(builder, join->source.select, NULL, &inner, 'n');
        } else {
            from = join->source.table;
            index_prefix(builder, scope, join->source.alias, meta_table(builder->meta, from),
                         join->on, &inner);
        }
        replace_with_row(&inner, number);
        scope_add(builder, joined, &join->source, false, number);
        match_stage(builder, joined, join->on, &inner);
        bson_document(bson, stage_key(&inner, item));
        char field[16];
        snprintf(field, sizeof field, "$a%d", number);
        bson_string(bson, "$replaceWith", field);
        bson_close(bson);
        bson_close(bson);  // pipeline
        free(joined);
        if (from != NULL) {
            bson_string(bson, "from", from);
        }
        snprintf(field, sizeof field, "a%d", number);
        bson_string(bson, "as", field);
        bson_close(bson);
        bson_close(bson);
        bson_document(bson, stage_key(stages, item));
        bson_document(bson, "$unwind");
        snprintf(field, sizeof field, "$a%d", number);
        bson_string(bson, "path", field);
        bson_bool(bson, "preserveNullAndEmptyArrays", join->keep);
        bson_close(bson);
        bson_close(bson);
        scope_add(builder, scope, &join->source, join->keep, number);
    }
    if (select->where != NULL) {
        match_stage(builder, scope, select->where, stages);
    }
    bool grouped = false;
    for (size_t index = 0; index < select->column_count; index++) {
        grouped = grouped || is_aggregate(select->columns[index]);
    }
    if (grouped) {
        for (size_t index = 0; index < select->column_count; index++) {
            Node *column = select->columns[index];
            place(builder, scope, is_aggregate(column) ? (column->count > 0 ? column->items[0] : NULL)
                                                       : column,
                  stages);
        }
        bson_document(bson, stage_key(stages, item));
        bson_document(bson, "$group");
        bson_null(bson, "_id");
        for (size_t index = 0; index < select->column_count; index++) {
            Node *column = select->columns[index];
            char name[16];
            snprintf(name, sizeof name, "g%zu", index);
            bson_document(bson, name);
            if (!is_aggregate(column)) {
                emit(builder, scope, column, bson, "$first");
            } else if (strcmp(column->name, "count") == 0) {
                if (column->count == 0 || column->items[0]->kind == N_STAR) {
                    bson_int32(bson, "$sum", 1);
                } else {
                    bson_document(bson, "$sum");
                    bson_array(bson, "$cond");
                    bson_document(bson, "0");
                    bson_array(bson, "$eq");
                    emit(builder, scope, column->items[0], bson, "0");
                    bson_null(bson, "1");
                    bson_close(bson);
                    bson_close(bson);
                    bson_int32(bson, "1", 0);
                    bson_int32(bson, "2", 1);
                    bson_close(bson);
                    bson_close(bson);
                }
            } else {
                char accumulator[8];
                snprintf(accumulator, sizeof accumulator, "$%s", column->name);
                if (column->count != 1) {
                    build_fail(builder, text_format("%s takes one value", column->name));
                }
                emit(builder, scope, column->items[0], bson, accumulator);
            }
            bson_close(bson);
        }
        bson_close(bson);
        bson_close(bson);
        bson_document(bson, stage_key(stages, item));
        bson_document(bson, "$project");
        bson_int32(bson, "_id", 0);
        for (size_t index = 0; index < select->column_count; index++) {
            char name[16];
            char path[16];
            snprintf(path, sizeof path, "$g%zu", index);
            const char *key = mode == 'v'   ? (index == 0 ? "v" : NULL)
                              : mode == 'n' ? select->names[index]
                                            : (snprintf(name, sizeof name, "c%zu", index), name);
            if (key != NULL) {
                bson_string(bson, key, path);
            }
        }
        bson_close(bson);
        bson_close(bson);
        free(scope);
        return collection;
    }
    bool sorted = select->order_count > 0 || mode == 'c' || select->limit >= 0 ||
                  select->offset > 0;
    if (sorted && !early_sorted && (select->order_count > 0 || select->from.table != NULL)) {
        for (size_t index = 0; index < select->order_count; index++) {
            place(builder, scope, select->order[index].value, stages);
        }
        if (select->order_count > 0) {
            bson_document(bson, stage_key(stages, item));
            bson_document(bson, "$addFields");
            for (size_t index = 0; index < select->order_count; index++) {
                char name[16];
                snprintf(name, sizeof name, "o%zu", index);
                emit(builder, scope, select->order[index].value, bson, name);
            }
            bson_close(bson);
            bson_close(bson);
        }
        bson_document(bson, stage_key(stages, item));
        bson_document(bson, "$sort");
        for (size_t index = 0; index < select->order_count; index++) {
            char name[16];
            snprintf(name, sizeof name, "o%zu", index);
            bson_int32(bson, name, select->order[index].descending ? -1 : 1);
        }
        if (select->has_from && select->from.table != NULL) {
            // Rows that tie, see `tie_direction`.
            char name[24];
            snprintf(name, sizeof name, "a%d._id", base);
            bson_int32(bson, name, tie_direction(select));
        }
        bson_close(bson);
        bson_close(bson);
    }
    if (select->offset > 0 && !early_paged) {
        bson_document(bson, stage_key(stages, item));
        bson_int64(bson, "$skip", select->offset);
        bson_close(bson);
    }
    if (select->limit >= 0 && !early_paged) {
        bson_document(bson, stage_key(stages, item));
        if (select->limit == 0) {
            // MongoDB takes no limit of 0.
            bson_document(bson, "$match");
            bson_document(bson, "$expr");
            bson_bool(bson, "$literal", false);
            bson_close(bson);
            bson_close(bson);
        } else {
            bson_int64(bson, "$limit", select->limit);
        }
        bson_close(bson);
    }
    for (size_t index = 0; index < select->column_count; index++) {
        if (mode != 'v' || index == 0) {
            place(builder, scope, select->columns[index], stages);
        }
    }
    bson_document(bson, stage_key(stages, item));
    bson_document(bson, "$project");
    bson_int32(bson, "_id", 0);
    for (size_t index = 0; index < select->column_count; index++) {
        char name[16];
        if (mode == 'v' && index > 0) {
            break;
        }
        const char *key = mode == 'v'   ? "v"
                          : mode == 'n' ? select->names[index]
                                        : (snprintf(name, sizeof name, "c%zu", index), name);
        Node *column = select->columns[index];
        if (column->kind == N_INTEGER || column->kind == N_TEXT || column->kind == N_TRUE) {
            // A constant column (`SELECT 1`) is a literal for `$project`.
            emit(builder, scope, column, bson, key);
        } else {
            emit(builder, scope, column, bson, key);
        }
    }
    if (select->column_count == 0 || (mode == 'v' && select->column_count == 0)) {
        bson_int32(bson, "v", 1);
    }
    bson_close(bson);
    bson_close(bson);
    free(scope);
    return collection;
}

// Runs an aggregation; calls `each` for every document it gives.
typedef void (*EachDocument)(void *context, const unsigned char *document);

// Runs a command that answers with a cursor (an aggregation or a `find`
// of `collection`, NULL for none); calls `each` for every document it
// gives.
static void run_cursor(Builder *builder, const char *collection, Bson *command,
                       EachDocument each, void *context) {
    const unsigned char *reply = NULL;
    char *failure = mongo_run(builder->mongo, command, &reply, NULL, true);
    for (;;) {
        if (failure != NULL) {
            build_fail(builder, failure);
        }
        BsonIter cursor;
        if (!bson_find(reply, "cursor", &cursor) || cursor.type != 0x03) {
            build_fail(builder, copy_text("MongoDB answered a query with no cursor"));
        }
        BsonIter batch;
        if (!bson_find(cursor.value, "firstBatch", &batch) &&
            !bson_find(cursor.value, "nextBatch", &batch)) {
            build_fail(builder, copy_text("MongoDB answered a query with no rows"));
        }
        // The reply is overwritten by the next command: the rows are
        // handled first.
        size_t length = bson_read_32(batch.value);
        unsigned char *rows = allocate_bytes(length);
        memcpy(rows, batch.value, length);
        BsonIter id;
        int64_t cursor_id = bson_find(cursor.value, "id", &id) ? bson_integer(&id) : 0;
        BsonIter row;
        bson_iter_start(&row, rows);
        while (bson_next(&row)) {
            if (row.type == 0x03) {
                each(context, row.value);
            }
        }
        free(rows);
        if (cursor_id == 0) {
            return;
        }
        Bson more = {0};
        bson_open(&more);
        bson_int64(&more, "getMore", cursor_id);
        bson_string(&more, "collection", collection != NULL ? collection : "$cmd.aggregate");
        failure = mongo_run(builder->mongo, &more, &reply, NULL, true);
    }
}

static void run_aggregate(Builder *builder, const char *collection, Bson *pipeline,
                          EachDocument each, void *context) {
    Bson command = {0};
    bson_open(&command);
    if (collection != NULL) {
        bson_string(&command, "aggregate", collection);
    } else {
        bson_int32(&command, "aggregate", 1);
    }
    bson_value(&command, "pipeline", 0x04, (const unsigned char *)pipeline->text.bytes,
               pipeline->text.length);
    bson_document(&command, "cursor");
    bson_close(&command);
    run_cursor(builder, collection, &command, each, context);
}

typedef struct ValuesContext {
    Bson *values;
    int count;
} ValuesContext;

static void collect_value(void *context, const unsigned char *document) {
    ValuesContext *gathered = context;
    char item[16];
    BsonIter found;
    bson_index(gathered->count++, item);
    if (bson_find(document, "v", &found)) {
        bson_value(gathered->values, item, found.type, found.value, found.length);
    } else {
        bson_null(gathered->values, item);
    }
}

// The values of a subquery's first column, run now, into `values` (an
// open array).
static void run_values(Builder *builder, Select *select, Bson *values, int64_t most) {
    Bson pipeline = {0};
    bson_open(&pipeline);
    Stages stages = {&pipeline, 0};
    const char *collection = build_select(builder, select, NULL, &stages, 'v');
    if (most > 0) {
        char item[16];
        bson_document(&pipeline, stage_key(&stages, item));
        bson_int32(&pipeline, "$limit", (int32_t)most);
        bson_close(&pipeline);
    }
    bson_close(&pipeline);
    ValuesContext context = {values, 0};
    run_aggregate(builder, collection, &pipeline, collect_value, &context);
    bson_free(&pipeline);
}

// ----- Running statements -----------------------------------------------------------------

static String *cell_of(unsigned char type, const unsigned char *value, size_t length) {
    BsonIter iter = {.type = type, .value = value, .length = length};
    char digits[48];
    switch (type) {
    case 0x10:
    case 0x12:
        snprintf(digits, sizeof digits, "%" PRId64, bson_integer(&iter));
        return tagged_c('i', digits);
    case 0x01: {
        double number = 0;
        bson_number(&iter, &number);
        Text text = {0};
        mjson_number(&text, number);
        String *cell = tagged_c('r', text.bytes);
        free(text.bytes);
        return cell;
    }
    case 0x02:
        return tagged('t', (const char *)value + 4, bson_read_32(value) - 1);
    case 0x08:
        return tagged_c('b', value[0] ? "1" : "0");
    case 0x0A:
    case 0x06:
        return tagged_c('n', "");
    default: {
        Text text = {0};
        bson_json_value(&text, type, value, length);
        String *cell = tagged_c('t', text.bytes != NULL ? text.bytes : "");
        free(text.bytes);
        return cell;
    }
    }
}

typedef struct CellsContext {
    Cells *cells;
    size_t columns;
    int64_t rows;
} CellsContext;

// The columns of a `find`, each read from its table's field (the
// projection keeps the fields as they are, see `find_select`).
typedef struct FieldCellsContext {
    Cells *cells;
    Select *select;
} FieldCellsContext;

static void collect_field_cells(void *context, const unsigned char *document) {
    FieldCellsContext *gathered = context;
    for (size_t index = 0; index < gathered->select->column_count; index++) {
        BsonIter found;
        if (bson_find(document, field_of(gathered->select->columns[index]->name), &found)) {
            cells_add(gathered->cells, cell_of(found.type, found.value, found.length));
        } else {
            cells_add(gathered->cells, tagged_c('n', ""));
        }
    }
}

// Whether a `find` filter matches one `_id` by equality (`{"_id": 7}`):
// at most one document, which MongoDB fetches straight from the `_id`
// index when the command has no sort.
static bool one_id_filter(const unsigned char *filter) {
    BsonIter field;
    bson_iter_start(&field, filter);
    if (!bson_next(&field) || strcmp(field.key, "_id") != 0 || field.type == 0x03 ||
        field.type == 0x04) {
        return false;
    }
    return !bson_next(&field);
}

static void collect_cells(void *context, const unsigned char *document) {
    CellsContext *gathered = context;
    for (size_t index = 0; index < gathered->columns; index++) {
        char name[16];
        snprintf(name, sizeof name, "c%zu", index);
        BsonIter found;
        if (bson_find(document, name, &found)) {
            cells_add(gathered->cells, cell_of(found.type, found.value, found.length));
        } else {
            cells_add(gathered->cells, tagged_c('n', ""));
        }
    }
    gathered->rows++;
}

// ----- Ranking the rows a vector index proposes ---------------------------------------
//
// A search by an indexed vector (`order_by(T.v.distance(q)).limit(n)`, see
// vectors.c) runs on the few dozen rows the graph proposes. MongoDB
// measuring them in a pipeline (a `$map` and `$sum` per sum of the
// distance, for each document) took most of its time: about 1.3 ms of the
// server's CPU a search, against 0.3 ms to read the documents. So those
// documents are read with `find`, as they are now (the graph's own copy of
// a vector may be behind), and measured here, as SQLite and Redis measure
// theirs (`vector_distance`); then sorted, null first as MongoDB sorts it,
// ties in `_id` order, and cut to the offset and limit.

typedef struct RankedDocument {
    unsigned char *document;
    double distance;  // NAN: none (not a vector of the size searched)
    int64_t id;
} RankedDocument;

typedef struct RankedContext {
    RankedDocument *documents;
    size_t count;
    size_t room;
    const char *field;
    const double *query;
    int64_t size;
    double norm;
    char kind;
    double *numbers;
} RankedContext;

static void ranked_collect(void *context, const unsigned char *document) {
    RankedContext *ranked = context;
    double distance = NAN;
    BsonIter found;
    if (bson_find(document, ranked->field, &found) && found.type == 0x04) {
        BsonIter item;
        bson_iter_start(&item, found.value);
        int64_t size = 0;
        bool numbers = true;
        while (numbers && bson_next(&item)) {
            double number = 0;
            numbers = size < ranked->size &&
                      (item.type == 0x01 || item.type == 0x10 || item.type == 0x12) &&
                      bson_number(&item, &number);
            if (numbers) {
                ranked->numbers[size++] = number;
            }
        }
        if (numbers && size == ranked->size && size > 0) {
            distance = vector_distance(ranked->numbers, ranked->query, size, ranked->kind,
                                       ranked->norm);
        }
    }
    BsonIter id;
    if (ranked->count == ranked->room) {
        ranked->room = ranked->room == 0 ? 64 : ranked->room * 2;
        ranked->documents = realloc(ranked->documents, ranked->room * sizeof(RankedDocument));
        if (ranked->documents == NULL) {
            out_of_memory();
        }
    }
    size_t length = bson_read_32(document);
    unsigned char *copy = allocate_bytes(length);
    memcpy(copy, document, length);
    ranked->documents[ranked->count++] = (RankedDocument){
        copy, distance, bson_find(document, "_id", &id) ? bson_integer(&id) : 0};
}

static int ranked_order(const void *a, const void *b) {
    const RankedDocument *x = a;
    const RankedDocument *y = b;
    bool x_none = isnan(x->distance);
    bool y_none = isnan(y->distance);
    if (x_none != y_none) {
        return x_none ? -1 : 1;
    }
    if (!x_none && x->distance != y->distance) {
        return x->distance < y->distance ? -1 : 1;
    }
    return x->id < y->id ? -1 : x->id > y->id ? 1 : 0;
}

// The search ranked here: true when `select` is one (a `find` of the rows
// the graph proposes, ordered by the distance of one of the table's vector
// columns to a vector known now), its rows then in `cells`.
static bool ranked_find(Builder *builder, Select *select, MetaTable *table, Cells *cells) {
    if (vector_nearest == NULL || select->order_count != 1 || select->order[0].descending ||
        select->limit <= 0 ||
        !prefix_covers(builder, select->from.alias, table, select->where)) {
        return false;
    }
    Node *order = select->order[0].value;
    if (order->kind != N_CALL || strcmp(order->name, "destrier_vector_distance") != 0 ||
        order->count != 3) {
        return false;
    }
    Node *column = order->items[0];
    if (column->kind != N_COLUMN ||
        (column->table != NULL && strcmp(column->table, select->from.alias) != 0)) {
        return false;
    }
    MetaColumn *meta = meta_column(table, column->name);
    if (meta == NULL || meta->kind != 'v') {
        return false;
    }
    String *known = constant_of(builder, order->items[1]);
    String *kind = constant_of(builder, order->items[2]);
    double *query = NULL;
    int64_t size = known != NULL && known->length > 0 && known->bytes[0] == 'v'
                       ? vector_numbers(known->bytes + 1, (size_t)known->length - 1, &query)
                       : -1;
    char which = kind != NULL && kind->length > 1 ? kind->bytes[1] : 0;
    if (known != NULL) {
        destrier_release(known);
    }
    if (kind != NULL) {
        destrier_release(kind);
    }
    if (size <= 0 || (which != 'c' && which != 'l' && which != 'i')) {
        free(query);
        return false;
    }
    RankedContext ranked = {.field = column->name, .query = query, .size = size, .kind = which};
    for (int64_t index = 0; index < size; index++) {
        ranked.norm += query[index] * query[index];
    }
    ranked.numbers = malloc((size_t)size * sizeof(double));
    if (ranked.numbers == NULL) {
        out_of_memory();
    }
    // The documents, whole fields as they are: the columns', the vector's.
    Bson matches = {0};
    bson_open(&matches);
    Stages stages = {&matches, 0};
    index_prefix(builder, NULL, select->from.alias, table, select->where, &stages);
    bson_close(&matches);
    Bson command = {0};
    bson_open(&command);
    bson_string(&command, "find", select->from.table);
    const unsigned char *written = (const unsigned char *)matches.text.bytes;
    BsonIter stage;
    BsonIter match;
    if (stages.count == 1) {
        bson_iter_start(&stage, written);
        bson_next(&stage);
        bson_find(stage.value, "$match", &match);
        bson_value(&command, "filter", 0x03, match.value, match.length);
    } else if (stages.count > 1) {
        char item[16];
        int made = 0;
        bson_document(&command, "filter");
        bson_array(&command, "$and");
        bson_iter_start(&stage, written);
        while (bson_next(&stage)) {
            bson_find(stage.value, "$match", &match);
            bson_value(&command, bson_index(made++, item), 0x03, match.value, match.length);
        }
        bson_close(&command);
        bson_close(&command);
    }
    bson_free(&matches);
    bson_int64(&command, "batchSize", INT32_MAX);
    bson_document(&command, "projection");
    bson_int32(&command, field_of(column->name), 1);
    for (size_t index = 0; index < select->column_count; index++) {
        const char *name = select->columns[index]->name;
        bool again = strcmp(name, "id") == 0 || strcmp(name, column->name) == 0;
        for (size_t before = 0; before < index && !again; before++) {
            again = strcmp(select->columns[before]->name, name) == 0;
        }
        if (!again) {
            bson_int32(&command, field_of(name), 1);
        }
    }
    bson_close(&command);
    run_cursor(builder, select->from.table, &command, ranked_collect, &ranked);
    qsort(ranked.documents, ranked.count, sizeof(RankedDocument), ranked_order);
    FieldCellsContext context = {cells, select};
    size_t start = select->offset > 0 ? (size_t)select->offset : 0;
    for (size_t index = start; index < ranked.count && index - start < (size_t)select->limit;
         index++) {
        collect_field_cells(&context, ranked.documents[index].document);
    }
    for (size_t index = 0; index < ranked.count; index++) {
        free(ranked.documents[index].document);
    }
    free(ranked.documents);
    free(ranked.numbers);
    free(query);
    return true;
}

// A plain query, read with `find` rather than an aggregation: one table,
// no joins, no aggregates, its columns the table's own, its condition the
// equalities (and `IN` lists) of values known now that `index_prefix`
// matches documents by (`prefix_covers`), its order of its own columns.
// MongoDB then reads the documents through the index with no pipeline:
// no `$replaceWith` making each a row, no `$expr` matching it again
// (about half the time of a lookup by id). False when the query is not
// plain (it is then an aggregation).
static bool find_select(Builder *builder, Select *select, Cells *cells) {
    if (!select->has_from || select->from.table == NULL || select->from.select != NULL ||
        select->join_count > 0 || select->column_count == 0) {
        return false;
    }
    const char *alias = select->from.alias;
    MetaTable *table = meta_table(builder->meta, select->from.table);
    if (table == NULL) {
        return false;
    }
    for (size_t index = 0; index < select->column_count; index++) {
        Node *column = select->columns[index];
        if (column->kind != N_COLUMN ||
            (column->table != NULL && strcmp(column->table, alias) != 0) ||
            (strcmp(column->name, "id") != 0 && meta_column(table, column->name) == NULL)) {
            return false;
        }
    }
    if (ranked_find(builder, select, table, cells)) {
        return true;
    }
    for (size_t index = 0; index < select->order_count; index++) {
        Node *value = select->order[index].value;
        if (value->kind != N_COLUMN ||
            (value->table != NULL && strcmp(value->table, alias) != 0) ||
            (strcmp(value->name, "id") != 0 && meta_column(table, value->name) == NULL)) {
            return false;
        }
    }
    if (!prefix_covers(builder, alias, table, select->where)) {
        return false;
    }
    if (select->limit == 0) {
        return true;
    }
    // The condition, as the `$match` stages `index_prefix` writes.
    Bson matches = {0};
    bson_open(&matches);
    Stages stages = {&matches, 0};
    index_prefix(builder, NULL, alias, table, select->where, &stages);
    bson_close(&matches);
    const unsigned char *written = (const unsigned char *)matches.text.bytes;
    Bson command = {0};
    bson_open(&command);
    bson_string(&command, "find", select->from.table);
    BsonIter stage;
    BsonIter match;
    bool one_id = false;
    if (stages.count == 1) {
        bson_iter_start(&stage, written);
        bson_next(&stage);
        bson_find(stage.value, "$match", &match);
        bson_value(&command, "filter", 0x03, match.value, match.length);
        one_id = one_id_filter(match.value);
    } else if (stages.count > 1) {
        char item[16];
        int made = 0;
        bson_document(&command, "filter");
        bson_array(&command, "$and");
        bson_iter_start(&stage, written);
        while (bson_next(&stage)) {
            bson_find(stage.value, "$match", &match);
            bson_value(&command, bson_index(made++, item), 0x03, match.value, match.length);
        }
        bson_close(&command);
        bson_close(&command);
    }
    bson_free(&matches);
    // Rows that tie, see `tie_direction`. A lookup of one `_id` has no
    // order to keep: without a sort MongoDB reads its document straight
    // from the `_id` index, with no query plan.
    if (!one_id) {
        bson_document(&command, "sort");
        bool by_id = false;
        for (size_t index = 0; index < select->order_count; index++) {
            const char *name = select->order[index].value->name;
            bool again = false;
            for (size_t before = 0; before < index; before++) {
                again = again || strcmp(select->order[before].value->name, name) == 0;
            }
            if (!again) {
                bson_int32(&command, field_of(name), select->order[index].descending ? -1 : 1);
            }
            by_id = by_id || strcmp(name, "id") == 0;
        }
        if (!by_id) {
            bson_int32(&command, "_id", tie_direction(select));
        }
        bson_close(&command);
    }
    if (select->offset > 0) {
        bson_int64(&command, "skip", select->offset);
    }
    if (select->limit > 0) {
        bson_int64(&command, "limit", select->limit);
    }
    // All the rows in the first answer (up to MongoDB's 16 MB a batch),
    // not 101 and the rest after a `getMore`.
    bson_int64(&command, "batchSize", select->limit > 0 ? select->limit : INT32_MAX);
    // The fields the columns read, kept as they are (an inclusion, which
    // MongoDB applies without evaluating an expression per field, unlike
    // renaming each to `c0`, `c1`, ...); `collect_field_cells` reads each
    // column from its field, a missing field giving none (null).
    bson_document(&command, "projection");
    bool with_id = false;
    for (size_t index = 0; index < select->column_count; index++) {
        with_id = with_id || strcmp(select->columns[index]->name, "id") == 0;
    }
    bson_int32(&command, "_id", with_id ? 1 : 0);
    for (size_t index = 0; index < select->column_count; index++) {
        const char *name = select->columns[index]->name;
        bool again = strcmp(name, "id") == 0;
        for (size_t before = 0; before < index && !again; before++) {
            again = strcmp(select->columns[before]->name, name) == 0;
        }
        if (!again) {
            bson_int32(&command, field_of(name), 1);
        }
    }
    bson_close(&command);
    FieldCellsContext context = {cells, select};
    run_cursor(builder, select->from.table, &command, collect_field_cells, &context);
    return true;
}

static void exec_select(Builder *builder, Select *select, Cells *cells, int64_t *columns) {
    if (find_select(builder, select, cells)) {
        *columns = (int64_t)select->column_count;
        return;
    }
    Bson pipeline = {0};
    bson_open(&pipeline);
    Stages stages = {&pipeline, 0};
    const char *collection = build_select(builder, select, NULL, &stages, 'c');
    bson_close(&pipeline);
    CellsContext context = {cells, select->column_count, 0};
    run_aggregate(builder, collection, &pipeline, collect_cells, &context);
    bson_free(&pipeline);
    *columns = (int64_t)select->column_count;
    bool grouped = false;
    for (size_t index = 0; index < select->column_count; index++) {
        grouped = grouped || is_aggregate(select->columns[index]);
    }
    if (grouped && context.rows == 0) {
        // An aggregate of no rows is one row: a count of 0, else null.
        for (size_t index = 0; index < select->column_count; index++) {
            Node *column = select->columns[index];
            bool count = is_aggregate(column) && strcmp(column->name, "count") == 0;
            cells_add(cells, count ? tagged_c('i', "0") : tagged_c('n', ""));
        }
    }
}

// The `_id`s of `table`'s rows where `condition` holds, as an open array
// filled in `ids`; their number.
static int64_t matching_ids(Builder *builder, const char *table, Node *condition, Bson *ids) {
    Node id = {.kind = N_COLUMN, .name = "id"};
    Node *columns[1] = {&id};
    char *names[1] = {"v"};
    Select select = {0};
    select.columns = columns;
    select.names = names;
    select.column_count = 1;
    select.has_from = true;
    select.from.table = (char *)table;
    select.from.alias = (char *)table;
    select.where = condition;
    select.limit = -1;
    ValuesContext context = {ids, 0};
    Bson pipeline = {0};
    bson_open(&pipeline);
    Stages stages = {&pipeline, 0};
    build_select(builder, &select, NULL, &stages, 'v');
    bson_close(&pipeline);
    run_aggregate(builder, table, &pipeline, collect_value, &context);
    bson_free(&pipeline);
    return context.count;
}

static void count_document(void *context, const unsigned char *document) {
    (void)document;
    (*(int64_t *)context)++;
}

// Whether `collection` has a document matching `filter` (a whole BSON
// document).
static bool any_matching(Builder *builder, const char *collection, const unsigned char *filter) {
    Bson command = {0};
    bson_open(&command);
    bson_string(&command, "find", collection);
    bson_value(&command, "filter", 0x03, filter, bson_read_32(filter));
    bson_int32(&command, "limit", 1);
    bson_document(&command, "projection");
    bson_int32(&command, "_id", 1);
    bson_close(&command);
    int64_t found = 0;
    run_cursor(builder, collection, &command, count_document, &found);
    return found > 0;
}

// Runs a write command (a document left open) in the statement's
// transaction; gives the number of documents it matched or changed.
static int64_t run_write(Builder *builder, Bson *command, const char *count_field) {
    const unsigned char *reply = NULL;
    int code = 0;
    char *failure = mongo_run(builder->mongo, command, &reply, &code, true);
    if (failure != NULL) {
        build_fail(builder, failure);
    }
    BsonIter found;
    return bson_find(reply, count_field, &found) ? bson_integer(&found) : 0;
}

// The next `id` of a table: counted in `destrier_counters`, outside the
// transaction, as SQL databases count theirs (an id is never used twice,
// even when a transaction is undone). In a transaction, taken in blocks
// (see "Transactions").
static int64_t next_id(Builder *builder, const char *table) {
    Mongo *mongo = builder->mongo;
    MongoIds *ids = NULL;
    for (size_t index = 0; index < mongo->ids_count; index++) {
        if (strcmp(mongo->ids[index].table, table) == 0) {
            ids = &mongo->ids[index];
        }
    }
    if (ids == NULL) {
        mongo->ids = realloc(mongo->ids, (mongo->ids_count + 1) * sizeof(MongoIds));
        if (mongo->ids == NULL) {
            out_of_memory();
        }
        ids = &mongo->ids[mongo->ids_count++];
        *ids = (MongoIds){copy_text(table), 1, 0, 1, false};
    }
    if (ids->next <= ids->last) {
        return ids->next++;
    }
    int64_t size = mongo->in_transaction ? ids->size : 1;
    Bson command = {0};
    bson_open(&command);
    bson_string(&command, "findAndModify", "destrier_counters");
    bson_document(&command, "query");
    bson_string(&command, "_id", table);
    bson_close(&command);
    bson_document(&command, "update");
    bson_document(&command, "$inc");
    bson_int64(&command, "n", size);
    bson_close(&command);
    bson_close(&command);
    bson_bool(&command, "upsert", true);
    bson_bool(&command, "new", true);
    const unsigned char *reply = NULL;
    char *failure = mongo_run(mongo, &command, &reply, NULL, false);
    if (failure != NULL) {
        build_fail(builder, failure);
    }
    BsonIter value;
    BsonIter n;
    if (!bson_find(reply, "value", &value) || value.type != 0x03 ||
        !bson_find(value.value, "n", &n)) {
        build_fail(builder, copy_text("MongoDB gave no next id"));
    }
    ids->last = bson_integer(&n);
    ids->next = ids->last - size + 1;
    if (mongo->in_transaction) {
        ids->taken = true;
        ids->size = size * 2 > MONGO_ID_BLOCK ? MONGO_ID_BLOCK : size * 2;
    }
    return ids->next++;
}

// A value of the program for a column of `kind`: an Int written to a Float
// column is a Float, as SQL databases make it.
static void bson_column_value(Bson *bson, const char *key, const String *value, char kind) {
    if (kind == 'r' && value->bytes[0] == 'i') {
        bson_double(bson, key, (double)strtoll(value->bytes + 1, NULL, 10));
        return;
    }
    bson_parameter(bson, key, value);
}

// A default written as JSON, as BSON under `key`.
static void bson_default(Builder *builder, Bson *bson, const char *key, const char *json,
                         char kind) {
    char *wrapped = text_format("{\"v\":%s}", json);
    Bson value = {0};
    char *failure = mjson_to_bson(wrapped, NULL, &value);
    free(wrapped);
    if (failure != NULL) {
        build_fail(builder, failure);
    }
    BsonIter found;
    bson_find((const unsigned char *)value.text.bytes, "v", &found);
    if (kind == 'r' && (found.type == 0x10 || found.type == 0x12)) {
        bson_double(bson, key, (double)bson_integer(&found));
    } else if (kind == 'i' && found.type == 0x10) {
        bson_int64(bson, key, bson_integer(&found));
    } else {
        bson_value(bson, key, found.type, found.value, found.length);
    }
    bson_free(&value);
}

// Each reference in `document` (of `table`) must be to a row that exists.
static void check_references(Builder *builder, MetaTable *table, const unsigned char *document,
                             const char *only) {
    for (size_t index = 0; table != NULL && index < table->count; index++) {
        MetaColumn *column = &table->columns[index];
        if (column->reference == NULL || (only != NULL && strcmp(only, column->name) != 0)) {
            continue;
        }
        BsonIter found;
        if (!bson_find(document, field_of(column->name), &found) || found.type == 0x0A) {
            continue;
        }
        // Known in this transaction: found before, or inserted by it.
        char *key = NULL;
        if (builder->mongo->in_transaction) {
            key = known_key(column->reference, found.type == 0x10 ? 0x12 : found.type,
                            found.value, found.length);
            if (found.type == 0x10) {
                free(key);
                int64_t widened = bson_integer(&found);
                key = known_key(column->reference, 0x12, (const unsigned char *)&widened, 8);
            }
            if (known_has(builder->mongo, key)) {
                free(key);
                continue;
            }
        }
        Bson filter = {0};
        bson_open(&filter);
        bson_value(&filter, "_id", found.type, found.value, found.length);
        bson_close(&filter);
        bool exists = any_matching(builder, column->reference,
                                   (const unsigned char *)filter.text.bytes);
        bson_free(&filter);
        if (exists && key != NULL) {
            known_add(builder->mongo, key);
            key = NULL;
        }
        free(key);
        if (!exists) {
            build_fail(builder, text_format("FOREIGN KEY constraint failed: %s.%s refers to a row "
                                            "of %s that does not exist",
                                            table->name, column->name, column->reference));
        }
    }
}

// The filter matching `document`'s values of the columns named in `names`
// (separated by commas); false when one of them is null, which matches no
// other row.
static bool key_filter(const unsigned char *document, const char *names, Bson *filter) {
    bson_open(filter);
    char *copy = copy_text(names);
    char **parts = NULL;
    size_t count = split_in_place(copy, ',', &parts);
    bool complete = true;
    for (size_t index = 0; index < count; index++) {
        BsonIter found;
        if (!bson_find(document, field_of(parts[index]), &found) || found.type == 0x0A) {
            complete = false;
            break;
        }
        bson_value(filter, field_of(parts[index]), found.type, found.value, found.length);
    }
    free(parts);
    free(copy);
    bson_close(filter);
    return complete;
}

// Whether a row with the same value of one of the table's unique keys
// exists (an insert's `ON CONFLICT DO NOTHING`).
static bool conflicts(Builder *builder, MetaTable *table, const char *collection,
                      const unsigned char *document) {
    if (table == NULL) {
        return false;
    }
    for (size_t index = 0; index < table->count + table->together_count; index++) {
        const char *names = NULL;
        if (index < table->count) {
            if (!table->columns[index].unique) {
                continue;
            }
            names = table->columns[index].name;
        } else {
            names = table->together[index - table->count];
        }
        Bson filter = {0};
        bool complete = key_filter(document, names, &filter);
        bool found = complete && any_matching(builder, collection,
                                              (const unsigned char *)filter.text.bytes);
        bson_free(&filter);
        if (found) {
            return true;
        }
    }
    return false;
}

// The values of `returning` read from a row: columns of the table only.
static void returning_cells(Builder *builder, Node **returning, size_t count,
                            const unsigned char *document, Cells *cells) {
    for (size_t index = 0; index < count; index++) {
        Node *node = returning[index];
        if (node->kind != N_COLUMN) {
            build_fail(builder, copy_text("MongoDB returns only columns from a write"));
        }
        BsonIter found;
        if (bson_find(document, field_of(node->name), &found)) {
            cells_add(cells, cell_of(found.type, found.value, found.length));
        } else {
            cells_add(cells, tagged_c('n', ""));
        }
    }
}

static int64_t update_ids(Builder *builder, const char *collection, MetaTable *table,
                          Assignment *set, size_t set_count, const unsigned char *ids);

// Whether the table has a unique key besides its id.
static bool has_unique_key(MetaTable *table) {
    if (table->together_count > 0) {
        return true;
    }
    for (size_t index = 0; index < table->count; index++) {
        if (table->columns[index].unique) {
            return true;
        }
    }
    return false;
}

static int64_t insert_row(Builder *builder, Parsed *parsed, MetaTable *table, String **values,
                          Cells *cells) {
    const char *collection = parsed->table;
    Bson document = {0};
    bson_open(&document);
    bool id_given = false;
    for (size_t index = 0; index < parsed->column_count; index++) {
        id_given = id_given || strcmp(parsed->columns[index], "id") == 0;
    }
    // Written in the order of the table's columns, after `_id`.
    if (table != NULL) {
        for (size_t index = 0; index < table->count; index++) {
            MetaColumn *column = &table->columns[index];
            const String *given = NULL;
            for (size_t each = 0; each < parsed->column_count; each++) {
                if (strcmp(parsed->columns[each], column->name) == 0) {
                    given = values[each];
                }
            }
            if (given != NULL) {
                bson_column_value(&document, column->name, given, column->kind);
            } else if (column->fallback != NULL) {
                bson_default(builder, &document, column->name, column->fallback, column->kind);
            } else {
                bson_null(&document, column->name);
            }
        }
    }
    for (size_t index = 0; index < parsed->column_count; index++) {
        if (meta_column(table, parsed->columns[index]) == NULL &&
            strcmp(parsed->columns[index], "id") != 0) {
            bson_parameter(&document, parsed->columns[index], values[index]);
        }
    }
    bson_close(&document);
    const unsigned char *row = (const unsigned char *)document.text.bytes;
    if (parsed->conflict == 'i' && conflicts(builder, table, collection, row)) {
        bson_free(&document);
        return 0;
    }
    if (parsed->conflict == 'u') {
        Text names = {0};
        for (size_t index = 0; index < parsed->key_count; index++) {
            text_add_c(&names, index > 0 ? "," : "");
            text_add_c(&names, parsed->keys[index]);
        }
        Bson filter = {0};
        bool complete = key_filter(row, names.bytes, &filter);
        free(names.bytes);
        if (complete) {
            // The rows of that key: updated with the insert's values at hand.
            Bson pipeline = {0};
            bson_open(&pipeline);
            bson_document(&pipeline, "0");
            bson_value(&pipeline, "$match", 0x03, (const unsigned char *)filter.text.bytes,
                       filter.text.length);
            bson_close(&pipeline);
            bson_document(&pipeline, "1");
            bson_document(&pipeline, "$project");
            bson_string(&pipeline, "v", "$_id");
            bson_close(&pipeline);
            bson_close(&pipeline);
            bson_close(&pipeline);
            Bson ids = {0};
            bson_open(&ids);
            ValuesContext context = {&ids, 0};
            run_aggregate(builder, collection, &pipeline, collect_value, &context);
            bson_close(&ids);
            bson_free(&pipeline);
            bson_free(&filter);
            if (context.count > 0) {
                builder->excluded = row;
                int64_t changed =
                    update_ids(builder, collection, table, parsed->set, parsed->set_count,
                               (const unsigned char *)ids.text.bytes);
                builder->excluded = NULL;
                bson_free(&ids);
                bson_free(&document);
                return changed > 0 ? 1 : 0;
            }
            bson_free(&ids);
        } else {
            bson_free(&filter);
        }
    }
    check_references(builder, table, row, NULL);
    // The document with its `_id` first.
    Bson inserted = {0};
    bson_open(&inserted);
    if (table != NULL && table->has_id && !id_given) {
        bson_int64(&inserted, "_id", next_id(builder, collection));
    } else if (id_given) {
        for (size_t index = 0; index < parsed->column_count; index++) {
            if (strcmp(parsed->columns[index], "id") == 0) {
                bson_parameter(&inserted, "_id", values[index]);
            }
        }
    }
    BsonIter field;
    bson_iter_start(&field, row);
    while (bson_next(&field)) {
        bson_value(&inserted, field.key, field.type, field.value, field.length);
    }
    bson_close(&inserted);
    bson_free(&document);
    Mongo *mongo = builder->mongo;
    if (mongo->in_transaction && table != NULL && table->has_id && !id_given) {
        // Its id is known to exist from now on in the transaction.
        BsonIter id;
        bson_find((const unsigned char *)inserted.text.bytes, "_id", &id);
        known_add(mongo, known_key(collection, id.type, id.value, id.length));
    }
    if (mongo->in_transaction && parsed->conflict == 0 && !id_given && table != NULL &&
        table->has_id && !has_unique_key(table)) {
        // Nothing can make it fail but MongoDB: sent with the others.
        char *failure = mongo_hold(mongo, collection, (const unsigned char *)inserted.text.bytes);
        if (failure != NULL) {
            bson_free(&inserted);
            build_fail(builder, failure);
        }
    } else {
        // Sent after those held back, in the order the program made them.
        char *failure = mongo_flush(mongo);
        if (failure != NULL) {
            bson_free(&inserted);
            build_fail(builder, failure);
        }
        Bson command = {0};
        bson_open(&command);
        bson_string(&command, "insert", collection);
        bson_array(&command, "documents");
        bson_value(&command, "0", 0x03, (const unsigned char *)inserted.text.bytes,
                   inserted.text.length);
        bson_close(&command);
        run_write(builder, &command, "n");
    }
    if (parsed->returning_count > 0) {
        returning_cells(builder, parsed->returning, parsed->returning_count,
                        (const unsigned char *)inserted.text.bytes, cells);
    }
    bson_free(&inserted);
    return 1;
}

typedef struct RowsContext {
    Text rows;
    size_t count;
} RowsContext;

static void keep_document(void *context, const unsigned char *document) {
    RowsContext *kept = context;
    text_add(&kept->rows, (const char *)document, bson_read_32(document));
    kept->count++;
}

static int64_t exec_insert(Builder *builder, Parsed *parsed, Cells *cells, int64_t *columns) {
    MetaTable *table = meta_table(builder->meta, parsed->table);
    *columns = (int64_t)parsed->returning_count;
    if (parsed->select == NULL) {
        String *values[64];
        size_t count = parsed->column_count;
        if (count > 64) {
            build_fail(builder, copy_text("MongoDB inserts at most 64 columns at once"));
        }
        for (size_t index = 0; index < count; index++) {
            values[index] = constant_of(builder, parsed->values[index]);
            if (values[index] == NULL) {
                for (size_t done = 0; done < index; done++) {
                    destrier_release(values[done]);
                }
                build_fail(builder, copy_text("MongoDB inserts only values of the program"));
            }
        }
        memcpy(builder->inserting, values, count * sizeof(String *));
        builder->inserting_count = count;
        int64_t changed = insert_row(builder, parsed, table, values, cells);
        builder->inserting_count = 0;
        for (size_t index = 0; index < count; index++) {
            destrier_release(values[index]);
        }
        return changed;
    }
    // INSERT ... SELECT: the rows first, then each inserted.
    Bson pipeline = {0};
    bson_open(&pipeline);
    Stages stages = {&pipeline, 0};
    const char *collection = build_select(builder, parsed->select, NULL, &stages, 'c');
    bson_close(&pipeline);
    RowsContext rows = {0};
    run_aggregate(builder, collection, &pipeline, keep_document, &rows);
    bson_free(&pipeline);
    int64_t changed = 0;
    size_t offset = 0;
    for (size_t row = 0; row < rows.count; row++) {
        const unsigned char *document = (const unsigned char *)rows.rows.bytes + offset;
        offset += bson_read_32(document);
        String *values[64];
        size_t count = parsed->column_count < 64 ? parsed->column_count : 64;
        for (size_t index = 0; index < count; index++) {
            char name[16];
            snprintf(name, sizeof name, "c%zu", index);
            BsonIter found;
            values[index] = bson_find(document, name, &found)
                                ? cell_of(found.type, found.value, found.length)
                                : tagged_c('n', "");
        }
        memcpy(builder->inserting, values, count * sizeof(String *));
        builder->inserting_count = count;
        changed += insert_row(builder, parsed, table, values, cells);
        builder->inserting_count = 0;
        for (size_t index = 0; index < count; index++) {
            destrier_release(values[index]);
        }
    }
    free(rows.rows.bytes);
    return changed;
}

// Sets the assignments on the rows of `ids` (a BSON array); the number
// matched.
// Whether `node` holds a subquery that reads the row around it.
static bool reads_row(Node *node) {
    if (node == NULL) {
        return false;
    }
    if (node->select != NULL && correlated(node->select)) {
        return true;
    }
    for (size_t index = 0; index < node->count; index++) {
        if (reads_row(node->items[index])) {
            return true;
        }
    }
    return false;
}

// An update whose values read each row in subqueries (`SET x = (SELECT
// ... WHERE m.id = t.row_id)`), which an update's pipeline cannot hold:
// the values are worked out by an aggregation first, then each document
// gets its own.
static int64_t update_each(Builder *builder, const char *collection, MetaTable *table,
                           Assignment *set, size_t set_count, const unsigned char *ids) {
    if (set_count > 63) {
        build_fail(builder, copy_text("MongoDB cannot change this many columns at once"));
    }
    Node *columns[64];
    char *names[64];
    char labels[64][16];
    for (size_t index = 0; index < set_count; index++) {
        columns[index] = set[index].value;
        snprintf(labels[index], sizeof labels[index], "c%zu", index);
        names[index] = labels[index];
    }
    Node id = {.kind = N_COLUMN, .name = "id"};
    columns[set_count] = &id;
    names[set_count] = "id";
    Select select = {0};
    select.columns = columns;
    select.names = names;
    select.column_count = set_count + 1;
    select.has_from = true;
    select.from.table = (char *)collection;
    select.from.alias = (char *)collection;
    select.limit = -1;
    Bson pipeline = {0};
    bson_open(&pipeline);
    Stages stages = {&pipeline, 0};
    char item[16];
    bson_document(&pipeline, stage_key(&stages, item));
    bson_document(&pipeline, "$match");
    bson_document(&pipeline, "_id");
    bson_value(&pipeline, "$in", 0x04, ids, bson_read_32(ids));
    bson_close(&pipeline);
    bson_close(&pipeline);
    bson_close(&pipeline);
    build_select(builder, &select, NULL, &stages, 'c');
    bson_close(&pipeline);
    RowsContext rows = {0};
    run_aggregate(builder, collection, &pipeline, keep_document, &rows);
    bson_free(&pipeline);
    int64_t changed = 0;
    size_t offset = 0;
    for (size_t row = 0; row < rows.count; row++) {
        const unsigned char *document = (const unsigned char *)rows.rows.bytes + offset;
        offset += bson_read_32(document);
        char key[16];
        BsonIter found;
        snprintf(key, sizeof key, "c%zu", set_count);
        if (!bson_find(document, key, &found)) {
            continue;
        }
        Bson command = {0};
        bson_open(&command);
        bson_string(&command, "update", collection);
        bson_array(&command, "updates");
        bson_document(&command, "0");
        bson_document(&command, "q");
        bson_value(&command, "_id", found.type, found.value, found.length);
        bson_close(&command);
        bson_document(&command, "u");
        bson_document(&command, "$set");
        for (size_t index = 0; index < set_count; index++) {
            MetaColumn *column = meta_column(table, set[index].column);
            const char *field = field_of(set[index].column);
            snprintf(key, sizeof key, "c%zu", index);
            BsonIter value;
            if (!bson_find(document, key, &value)) {
                bson_null(&command, field);
                continue;
            }
            String *cell = cell_of(value.type, value.value, value.length);
            bson_column_value(&command, field, cell, column != NULL ? column->kind : 0);
            destrier_release(cell);
        }
        bson_close(&command);
        bson_close(&command);
        bson_close(&command);
        bson_close(&command);
        changed += run_write(builder, &command, "n");
    }
    free(rows.rows.bytes);
    return changed;
}

static int64_t update_ids(Builder *builder, const char *collection, MetaTable *table,
                          Assignment *set, size_t set_count, const unsigned char *ids) {
    for (size_t index = 0; index < set_count; index++) {
        if (reads_row(set[index].value)) {
            return update_each(builder, collection, table, set, set_count, ids);
        }
    }
    Scope scope = {0};
    scope.root = true;
    Source source = {(char *)collection, NULL, (char *)collection};
    scope_add(builder, &scope, &source, false, builder->next++);
    for (size_t index = 0; index < set_count; index++) {
        place(builder, &scope, set[index].value, NULL);
    }
    // References given as values must exist.
    for (size_t index = 0; index < set_count; index++) {
        MetaColumn *column = meta_column(table, set[index].column);
        String *value = column != NULL && column->reference != NULL
                            ? constant_of(builder, set[index].value)
                            : NULL;
        if (value != NULL) {
            Bson row = {0};
            bson_open(&row);
            bson_parameter(&row, field_of(column->name), value);
            bson_close(&row);
            check_references(builder, table, (const unsigned char *)row.text.bytes,
                             column->name);
            bson_free(&row);
            destrier_release(value);
        }
    }
    Bson command = {0};
    bson_open(&command);
    bson_string(&command, "update", collection);
    bson_array(&command, "updates");
    bson_document(&command, "0");
    bson_document(&command, "q");
    bson_document(&command, "_id");
    bson_value(&command, "$in", 0x04, ids, bson_read_32(ids));
    bson_close(&command);
    bson_close(&command);
    bson_array(&command, "u");
    bson_document(&command, "0");
    bson_document(&command, "$set");
    for (size_t index = 0; index < set_count; index++) {
        MetaColumn *column = meta_column(table, set[index].column);
        String *value = constant_of(builder, set[index].value);
        const char *field = field_of(set[index].column);
        if (value != NULL) {
            bson_document(&command, field);
            bson_column_value(&command, "$literal", value, column != NULL ? column->kind : 0);
            bson_close(&command);
            destrier_release(value);
            continue;
        }
        emit(builder, &scope, set[index].value, &command, field);
    }
    bson_close(&command);
    bson_close(&command);
    bson_close(&command);
    bson_bool(&command, "multi", true);
    bson_close(&command);
    bson_close(&command);
    return run_write(builder, &command, "n");
}

static int64_t exec_update(Builder *builder, Parsed *parsed, Cells *cells, int64_t *columns) {
    MetaTable *table = meta_table(builder->meta, parsed->table);
    *columns = (int64_t)parsed->returning_count;
    Bson ids = {0};
    bson_open(&ids);
    int64_t count = matching_ids(builder, parsed->table, parsed->where, &ids);
    bson_close(&ids);
    if (count == 0) {
        bson_free(&ids);
        return 0;
    }
    int64_t changed = update_ids(builder, parsed->table, table, parsed->set, parsed->set_count,
                                 (const unsigned char *)ids.text.bytes);
    if (parsed->returning_count > 0) {
        Bson pipeline = {0};
        bson_open(&pipeline);
        bson_document(&pipeline, "0");
        bson_document(&pipeline, "$match");
        bson_document(&pipeline, "_id");
        bson_value(&pipeline, "$in", 0x04, (const unsigned char *)ids.text.bytes,
                   ids.text.length);
        bson_close(&pipeline);
        bson_close(&pipeline);
        bson_close(&pipeline);
        bson_document(&pipeline, "1");
        bson_document(&pipeline, "$sort");
        bson_int32(&pipeline, "_id", 1);
        bson_close(&pipeline);
        bson_close(&pipeline);
        bson_close(&pipeline);
        RowsContext rows = {0};
        run_aggregate(builder, parsed->table, &pipeline, keep_document, &rows);
        bson_free(&pipeline);
        size_t offset = 0;
        for (size_t row = 0; row < rows.count; row++) {
            const unsigned char *document = (const unsigned char *)rows.rows.bytes + offset;
            offset += bson_read_32(document);
            returning_cells(builder, parsed->returning, parsed->returning_count, document, cells);
        }
        free(rows.rows.bytes);
    }
    bson_free(&ids);
    return changed;
}

// `{column: {$in: ids}}`.
static void in_filter(Bson *filter, const char *field, const unsigned char *ids) {
    bson_open(filter);
    bson_document(filter, field);
    bson_value(filter, "$in", 0x04, ids, bson_read_32(ids));
    bson_close(filter);
    bson_close(filter);
}

// Deletes the rows of `ids` from `table`, doing what the references to
// them say first: deleting the rows that refer to them (cascade), clearing
// the reference (clear), or failing (restrict).
static int64_t delete_ids(Builder *builder, const char *table, const unsigned char *ids,
                          int depth) {
    if (depth > 32) {
        build_fail(builder, copy_text("references cascade too deeply"));
    }
    MongoMeta *meta = builder->meta;
    for (size_t index = 0; meta != NULL && index < meta->count; index++) {
        MetaTable *other = &meta->tables[index];
        for (size_t each = 0; each < other->count; each++) {
            MetaColumn *column = &other->columns[each];
            if (column->reference == NULL || strcmp(column->reference, table) != 0) {
                continue;
            }
            Bson filter = {0};
            in_filter(&filter, field_of(column->name), ids);
            if (column->on_delete == 'r') {
                bool found =
                    any_matching(builder, other->name, (const unsigned char *)filter.text.bytes);
                bson_free(&filter);
                if (found) {
                    build_fail(builder,
                               text_format("FOREIGN KEY constraint failed: rows of %s refer "
                                           "to the row of %s being deleted",
                                           other->name, table));
                }
            } else if (column->on_delete == 'n') {
                Bson command = {0};
                bson_open(&command);
                bson_string(&command, "update", other->name);
                bson_array(&command, "updates");
                bson_document(&command, "0");
                bson_value(&command, "q", 0x03, (const unsigned char *)filter.text.bytes,
                           filter.text.length);
                bson_document(&command, "u");
                bson_document(&command, "$set");
                bson_null(&command, field_of(column->name));
                bson_close(&command);
                bson_close(&command);
                bson_bool(&command, "multi", true);
                bson_close(&command);
                bson_close(&command);
                run_write(builder, &command, "n");
                bson_free(&filter);
            } else {
                // The rows referring to these, deleted in turn.
                Bson pipeline = {0};
                bson_open(&pipeline);
                bson_document(&pipeline, "0");
                bson_value(&pipeline, "$match", 0x03, (const unsigned char *)filter.text.bytes,
                           filter.text.length);
                bson_close(&pipeline);
                bson_document(&pipeline, "1");
                bson_document(&pipeline, "$project");
                bson_string(&pipeline, "v", "$_id");
                bson_close(&pipeline);
                bson_close(&pipeline);
                bson_close(&pipeline);
                Bson children = {0};
                bson_open(&children);
                ValuesContext context = {&children, 0};
                run_aggregate(builder, other->name, &pipeline, collect_value, &context);
                bson_close(&children);
                bson_free(&pipeline);
                bson_free(&filter);
                if (context.count > 0) {
                    delete_ids(builder, other->name, (const unsigned char *)children.text.bytes,
                               depth + 1);
                }
                bson_free(&children);
            }
        }
    }
    Bson filter = {0};
    in_filter(&filter, "_id", ids);
    Bson command = {0};
    bson_open(&command);
    bson_string(&command, "delete", table);
    bson_array(&command, "deletes");
    bson_document(&command, "0");
    bson_value(&command, "q", 0x03, (const unsigned char *)filter.text.bytes,
               filter.text.length);
    bson_int32(&command, "limit", 0);
    bson_close(&command);
    bson_close(&command);
    bson_free(&filter);
    return run_write(builder, &command, "n");
}

static int64_t exec_delete(Builder *builder, Parsed *parsed) {
    Bson ids = {0};
    bson_open(&ids);
    int64_t count = matching_ids(builder, parsed->table, parsed->where, &ids);
    bson_close(&ids);
    int64_t changed =
        count > 0 ? delete_ids(builder, parsed->table, (const unsigned char *)ids.text.bytes, 0)
                  : 0;
    bson_free(&ids);
    return changed;
}

// ----- The lock of an atomic block running again ------------------------------------------
//
// An atomic block whose transaction conflicted runs again alone, as on
// Postgres: it takes the lock below, and every other atomic transaction
// waits for it to be free before it begins. The lock is a document of
// `destrier_lock` held for at most a minute, so that a program that dies
// holding it does not hold it for ever.

#define MONGO_LOCK_MILLISECONDS 60000

static int64_t milliseconds_now(void) {
    struct timespec now;
    clock_gettime(CLOCK_REALTIME, &now);
    return (int64_t)now.tv_sec * 1000 + now.tv_nsec / 1000000;
}

static char *mongo_lock_command(Mongo *mongo, bool take) {
    Bson command = {0};
    bson_open(&command);
    bson_string(&command, "findAndModify", "destrier_lock");
    bson_document(&command, "query");
    bson_string(&command, "_id", "atomic");
    if (take) {
        bson_array(&command, "$or");
        bson_document(&command, "0");
        bson_null(&command, "holder");
        bson_close(&command);
        bson_document(&command, "1");
        bson_document(&command, "until");
        bson_int64(&command, "$lt", milliseconds_now());
        bson_close(&command);
        bson_close(&command);
        bson_close(&command);
    } else {
        bson_binary(&command, "holder", 4, mongo->session, 16);
    }
    bson_close(&command);
    bson_document(&command, "update");
    bson_document(&command, "$set");
    if (take) {
        bson_binary(&command, "holder", 4, mongo->session, 16);
        bson_int64(&command, "until", milliseconds_now() + MONGO_LOCK_MILLISECONDS);
    } else {
        bson_null(&command, "holder");
    }
    bson_close(&command);
    bson_close(&command);
    bson_bool(&command, "upsert", take);
    const unsigned char *reply = NULL;
    int code = 0;
    char *failure = mongo_run_on(mongo, &command, mongo->database, &reply, &code, false);
    if (failure != NULL && code == 11000) {
        // Held by another: the upsert found no free lock.
        free(failure);
        return copy_text("held");
    }
    if (failure == NULL && take) {
        BsonIter found;
        // `value` is the document before the change: null when made.
        (void)found;
    }
    return failure;
}

// Whether another program's block holds the lock.
static char *mongo_lock_held(Mongo *mongo, bool *held_out) {
    {
        Bson command = {0};
        bson_open(&command);
        bson_string(&command, "find", "destrier_lock");
        bson_document(&command, "filter");
        bson_string(&command, "_id", "atomic");
        bson_close(&command);
        bson_int32(&command, "limit", 1);
        const unsigned char *reply = NULL;
        char *failure = mongo_run_on(mongo, &command, mongo->database, &reply, NULL, false);
        if (failure != NULL) {
            return failure;
        }
        bool held = false;
        BsonIter cursor;
        BsonIter batch;
        if (bson_find(reply, "cursor", &cursor) && cursor.type == 0x03 &&
            bson_find(cursor.value, "firstBatch", &batch)) {
            BsonIter first;
            bson_iter_start(&first, batch.value);
            if (bson_next(&first) && first.type == 0x03) {
                BsonIter holder;
                BsonIter until;
                held = bson_find(first.value, "holder", &holder) && holder.type == 0x05 &&
                       memcmp(holder.value + 5, mongo->session, 16) != 0 &&
                       bson_find(first.value, "until", &until) &&
                       bson_integer(&until) > milliseconds_now();
            }
        }
        *held_out = held;
        return NULL;
    }
}

// Waits until no other program's block holds the lock.
static char *mongo_lock_wait(Mongo *mongo) {
    int64_t limit = milliseconds_now() + MONGO_LOCK_MILLISECONDS;
    for (;;) {
        bool held = false;
        char *failure = mongo_lock_held(mongo, &held);
        if (failure != NULL || !held || milliseconds_now() > limit) {
            return failure;
        }
        struct timespec pause = {0, 2 * 1000 * 1000};
        nanosleep(&pause, NULL);
    }
}

// Lists (or unlists) this connection's transaction in
// `destrier_running`, outside it, with the time it stops counting.
static char *mongo_running(Mongo *mongo, bool add) {
    Bson command = {0};
    bson_open(&command);
    if (add) {
        bson_string(&command, "update", "destrier_running");
        bson_array(&command, "updates");
        bson_document(&command, "0");
        bson_document(&command, "q");
        bson_binary(&command, "_id", 4, mongo->session, 16);
        bson_close(&command);
        bson_document(&command, "u");
        bson_document(&command, "$set");
        bson_int64(&command, "until", milliseconds_now() + MONGO_LOCK_MILLISECONDS);
        bson_close(&command);
        bson_close(&command);
        bson_bool(&command, "upsert", true);
        bson_close(&command);
        bson_close(&command);
    } else {
        bson_string(&command, "delete", "destrier_running");
        bson_array(&command, "deletes");
        bson_document(&command, "0");
        bson_document(&command, "q");
        bson_binary(&command, "_id", 4, mongo->session, 16);
        bson_close(&command);
        bson_int32(&command, "limit", 1);
        bson_close(&command);
        bson_close(&command);
    }
    const unsigned char *reply = NULL;
    return mongo_run_on(mongo, &command, mongo->database, &reply, NULL, false);
}

// Before a transaction: waits for no block to run alone, listed in
// `destrier_running` so that one starting to run alone waits for this
// transaction to end. Listed first and checked after, so that the two
// never miss each other.
static char *mongo_enter(Mongo *mongo) {
    if (mongo->alone) {
        return NULL;
    }
    for (;;) {
        char *failure = mongo_running(mongo, true);
        if (failure != NULL) {
            return failure;
        }
        mongo->entered = true;
        bool held = false;
        failure = mongo_lock_held(mongo, &held);
        if (failure != NULL || !held) {
            return failure;
        }
        mongo->entered = false;
        failure = mongo_running(mongo, false);
        if (failure == NULL) {
            failure = mongo_lock_wait(mongo);
        }
        if (failure != NULL) {
            return failure;
        }
    }
}

// After a transaction: no longer listed.
static void mongo_leave(Mongo *mongo) {
    if (mongo->entered) {
        mongo->entered = false;
        free(mongo_running(mongo, false));
    }
}

// Waits until no other transaction is listed in `destrier_running`.
static char *mongo_running_wait(Mongo *mongo) {
    int64_t limit = milliseconds_now() + MONGO_LOCK_MILLISECONDS;
    for (;;) {
        Bson command = {0};
        bson_open(&command);
        bson_string(&command, "find", "destrier_running");
        bson_document(&command, "filter");
        bson_document(&command, "_id");
        bson_binary(&command, "$ne", 4, mongo->session, 16);
        bson_close(&command);
        bson_document(&command, "until");
        bson_int64(&command, "$gt", milliseconds_now());
        bson_close(&command);
        bson_close(&command);
        bson_int32(&command, "limit", 1);
        const unsigned char *reply = NULL;
        char *failure = mongo_run_on(mongo, &command, mongo->database, &reply, NULL, false);
        if (failure != NULL) {
            return failure;
        }
        bool running = false;
        BsonIter cursor;
        BsonIter batch;
        if (bson_find(reply, "cursor", &cursor) && cursor.type == 0x03 &&
            bson_find(cursor.value, "firstBatch", &batch)) {
            BsonIter first;
            bson_iter_start(&first, batch.value);
            running = bson_next(&first);
        }
        if (!running || milliseconds_now() > limit) {
            return NULL;
        }
        struct timespec pause = {0, 1000 * 1000};
        nanosleep(&pause, NULL);
    }
}

static char *mongo_lock_take(Mongo *mongo) {
    int64_t limit = milliseconds_now() + MONGO_LOCK_MILLISECONDS;
    mongo_leave(mongo);
    for (;;) {
        char *failure = mongo_lock_command(mongo, true);
        if (failure == NULL) {
            mongo->alone = true;
            return mongo_running_wait(mongo);
        }
        if (strcmp(failure, "held") != 0 || milliseconds_now() > limit) {
            return failure;
        }
        free(failure);
        struct timespec pause = {0, 2 * 1000 * 1000};
        nanosleep(&pause, NULL);
    }
}

// ----- MongoDB commands written as JSON ----------------------------------------------------

static bool command_is(const char *json, const char *name) {
    const char *at = json;
    while (*at == '{' || isspace((unsigned char)*at)) {
        at++;
    }
    size_t length = strlen(name);
    return *at == '"' && strncmp(at + 1, name, length) == 0 && at[1 + length] == '"';
}

// The derived indexes of the collections listed in `{"destrierIndexes":
// [names], "prefix": text}` (the `mongo` backend's query listing them), as
// cells: name, collection, name, collection...
static char *mongo_list_indexes(Mongo *mongo, const char *json, Cells *cells, int64_t *columns) {
    Bson given = {0};
    char *failure = mjson_to_bson(json, NULL, &given);
    BsonIter names;
    BsonIter prefix_field;
    if (failure != NULL || !bson_find((const unsigned char *)given.text.bytes, "destrierIndexes",
                                      &names) ||
        names.type != 0x04) {
        bson_free(&given);
        return failure != NULL ? failure : copy_text("destrierIndexes takes a list of names");
    }
    const char *prefix = bson_find((const unsigned char *)given.text.bytes, "prefix",
                                   &prefix_field)
                             ? bson_text(&prefix_field)
                             : "";
    size_t prefix_length = prefix != NULL ? strlen(prefix) : 0;
    BsonIter name;
    bson_iter_start(&name, names.value);
    while (failure == NULL && bson_next(&name)) {
        const char *collection = bson_text(&name);
        if (collection == NULL) {
            continue;
        }
        Bson command = {0};
        bson_open(&command);
        bson_string(&command, "listIndexes", collection);
        const unsigned char *reply = NULL;
        int code = 0;
        failure = mongo_run(mongo, &command, &reply, &code, false);
        if (failure != NULL) {
            if (code == 26) {
                // No such collection yet: no indexes.
                free(failure);
                failure = NULL;
            }
            continue;
        }
        // A collection has few indexes: the first batch holds them all.
        BsonIter cursor;
        BsonIter batch;
        if (!bson_find(reply, "cursor", &cursor) || cursor.type != 0x03 ||
            !bson_find(cursor.value, "firstBatch", &batch) || batch.type != 0x04) {
            continue;
        }
        BsonIter index;
        bson_iter_start(&index, batch.value);
        while (bson_next(&index)) {
            BsonIter index_name;
            if (index.type != 0x03 || !bson_find(index.value, "name", &index_name)) {
                continue;
            }
            const char *text = bson_text(&index_name);
            if (text != NULL && strncmp(text, prefix, prefix_length) == 0) {
                cells_add(cells, tagged_c('t', text));
                cells_add(cells, tagged_c('t', collection));
            }
        }
    }
    bson_free(&given);
    *columns = 2;
    return failure;
}

// Runs a command given as JSON. Changes of the schema run outside the
// transaction (MongoDB takes none inside one); `renameCollection` is
// given the database's name and runs on `admin`.
static char *mongo_json_command(Mongo *mongo, const char *json, List *parameters, Cells *cells,
                                int64_t *columns) {
    static const char *const outside[] = {"create",      "createIndexes", "collMod",
                                          "drop",        "dropIndexes",   "renameCollection",
                                          "dropDatabase"};
    bool schema = false;
    for (size_t index = 0; index < sizeof outside / sizeof *outside; index++) {
        schema = schema || command_is(json, outside[index]);
    }
    char *failure = NULL;
    if (schema && mongo->in_transaction && mongo->started && mongo->poisoned == NULL) {
        // A transaction cannot use a collection made or changed after it
        // started: as on MySQL, a change of the schema commits the work
        // before it, and what follows is in a new transaction.
        failure = mongo_end(mongo, true);
        if (failure != NULL) {
            return failure;
        }
        mongo_begin(mongo);
    }
    Bson command = {0};
    const char *database = mongo->database;
    if (command_is(json, "renameCollection")) {
        // {"renameCollection": "a", "to": "b"}: names in this database.
        Bson given = {0};
        failure = mjson_to_bson(json, parameters, &given);
        if (failure != NULL) {
            bson_free(&given);
            return failure;
        }
        bson_open(&command);
        BsonIter field;
        bson_iter_start(&field, (const unsigned char *)given.text.bytes);
        while (bson_next(&field)) {
            if (field.type == 0x02 &&
                (strcmp(field.key, "renameCollection") == 0 || strcmp(field.key, "to") == 0)) {
                char *full = text_format("%s.%s", mongo->database, bson_text(&field));
                bson_string(&command, field.key, full);
                free(full);
            } else {
                bson_value(&command, field.key, field.type, field.value, field.length);
            }
        }
        bson_free(&given);
        database = "admin";
    } else {
        failure = mjson_to_bson(json, parameters, &command);
        if (failure != NULL) {
            bson_free(&command);
            return failure;
        }
        // Reopened, for the fields `mongo_run` adds.
        command.text.length--;
        command.starts[command.depth++] = 0;
    }
    const unsigned char *reply = NULL;
    int code = 0;
    failure = mongo_run_on(mongo, &command, database, &reply, &code, !schema);
    if (failure != NULL) {
        // Made already, or dropped already: as asked.
        if ((code == 48 && command_is(json, "create")) ||
            (code == 26 && (command_is(json, "drop") || command_is(json, "dropIndexes"))) ||
            (code == 27 && command_is(json, "dropIndexes"))) {
            free(failure);
            failure = NULL;
        } else {
            return failure;
        }
    }
    if (cells != NULL && reply != NULL && failure == NULL) {
        Text text = {0};
        bson_json(&text, reply, false);
        cells_add(cells, tagged_c('t', text.bytes));
        free(text.bytes);
        *columns = 1;
    }
    return NULL;
}

// ----- The driver's operations --------------------------------------------------------------

typedef struct SavepointMark {
    char name[32];
    int64_t writes;
} SavepointMark;

static _Thread_local SavepointMark savepoint_marks[64];
static _Thread_local int savepoint_mark_count = 0;
static _Thread_local int64_t mongo_writes = 0;

static char *mongo_statement(Mongo *mongo, Parsed *parsed, List *parameters, Cells *cells,
                             int64_t *columns, int64_t *changed) {
    jmp_buf fail;
    Builder *builder = allocate_bytes(sizeof(Builder));
    memset(builder, 0, sizeof(Builder));
    builder->mongo = mongo;
    builder->parameters = parameters;
    builder->meta = mongo_meta(mongo);
    builder->fail = &fail;
    char *failure = NULL;
    if (destrier_setjmp(fail) != 0) {
        failure = builder->failure != NULL ? builder->failure : copy_text("the statement failed");
        for (size_t index = 0; index < builder->inserting_count; index++) {
            destrier_release(builder->inserting[index]);
        }
    } else if (parsed->kind == S_SELECT) {
        exec_select(builder, parsed->select, cells, columns);
    } else if (parsed->kind == S_INSERT) {
        *changed = exec_insert(builder, parsed, cells, columns);
    } else if (parsed->kind == S_UPDATE) {
        *changed = exec_update(builder, parsed, cells, columns);
    } else {
        *changed = exec_delete(builder, parsed);
    }
    for (size_t index = 0; index < builder->placed_count; index++) {
        free(builder->placed[index].values);
    }
    free(builder);
    return failure;
}

static char *mongo_transaction_statement(Mongo *mongo, Parsed *parsed) {
    char action = parsed->action;
    if (action == 'O') {
        bool on_secondary = false;
        char *failure = mongo_read_begin(mongo, &on_secondary);
        if (failure != NULL || on_secondary) {
            return failure;
        }
        action = 'B';  // on the primary, as any block
    }
    if (mongo->reading && (action == 'C' || action == 'R')) {
        mongo->reading = false;
        return NULL;
    }
    if (mongo->reading) {
        return NULL;  // savepoints of blocks inside it: nothing to undo
    }
    switch (action) {
    case 'B': {
        char *failure = mongo_enter(mongo);
        if (failure != NULL) {
            return failure;
        }
        mongo_begin(mongo);
        mongo->writes_at_begin = mongo_writes;
        savepoint_mark_count = 0;
        return NULL;
    }
    case 'C':
    case 'R': {
        char *failure = mongo_end(mongo, parsed->action == 'C');
        mongo_leave(mongo);
        return failure;
    }
    case 'S':
        if (savepoint_mark_count < 64) {
            snprintf(savepoint_marks[savepoint_mark_count].name, 32, "%s", parsed->savepoint);
            savepoint_marks[savepoint_mark_count++].writes = mongo_writes;
        }
        return NULL;
    case 'L':
        return NULL;
    case 'T':
        // MongoDB cannot undo part of a transaction: fine when nothing was
        // written since the savepoint, else the whole transaction fails.
        for (int index = savepoint_mark_count - 1; index >= 0; index--) {
            if (strcmp(savepoint_marks[index].name, parsed->savepoint) == 0) {
                if (savepoint_marks[index].writes != mongo_writes && mongo->poisoned == NULL) {
                    mongo->poisoned = copy_text(
                        "an atomic block inside this one failed after writing, and MongoDB "
                        "cannot undo part of a transaction: the whole block is undone");
                }
                savepoint_mark_count = index;
                return NULL;
            }
        }
        return NULL;
    case 'K':
        return mongo_lock_take(mongo);
    case 'U':
        if (mongo->alone) {
            mongo->alone = false;
            free(mongo_lock_command(mongo, false));
        }
        return NULL;
    default:
        return NULL;
    }
}

static bool mongo_vector_search(Connection *connection, const char *statement, List *parameters,
                                Expected *expected, Cells *cells, int64_t *columns,
                                int64_t *changed, char **failure);

static char *mongo_execute(Connection *connection, const char *statement, List *parameters,
                           Expected *expected, Cells *cells, int64_t *columns, int64_t *changed) {
    (void)expected;
    Mongo *mongo = connection->handle;
    const char *start = statement;
    while (isspace((unsigned char)*start)) {
        start++;
    }
    char *failure = NULL;
    if (*start == '#') {
        mongo_meta_set(mongo->owner, start);
        return NULL;
    }
    if (*start == '{' && strchr(start, '\x1c') != NULL) {
        // Several commands (a table's collection and its indexes), run in
        // order.
        char *copy = strdup(start);
        char *each = copy;
        while (failure == NULL && each != NULL) {
            char *next = strchr(each, '\x1c');
            if (next != NULL) {
                *next++ = '\0';
            }
            failure = mongo_execute(connection, each, parameters, expected, cells, columns,
                                    changed);
            each = next;
        }
        free(copy);
        return failure;
    }
    if (*start == '{') {
        failure = mongo_flush(mongo);
        if (failure != NULL) {
            return failure;
        }
        known_forget(mongo);
        if (command_is(start, "destrierIndexes")) {
            failure = mongo_list_indexes(mongo, start, cells, columns);
            connection->broken = mongo->broken;
            return failure;
        }
        failure = mongo_json_command(mongo, start, parameters, cells, columns);
        if (mongo->in_transaction) {
            mongo_writes++;
        }
        connection->broken = mongo->broken;
        return failure;
    }
    // A search by an indexed vector column, on the documents its graph
    // proposes (vectors.c).
    if (start[0] == 'S' && strstr(start, "destrier_vector_distance(") != NULL &&
        mongo_vector_search(connection, start, parameters, expected, cells, columns, changed,
                            &failure)) {
        return failure;
    }
    Parsed *parsed = NULL;
    failure = statement_parsed(start, &parsed);
    if (failure != NULL) {
        return failure;
    }
    if (parsed->kind == S_TRANSACTION) {
        failure = mongo_transaction_statement(mongo, parsed);
        connection->broken = mongo->broken;
        return failure;
    }
    bool writes = parsed->kind != S_SELECT;
    if (parsed->kind != S_INSERT || parsed->select != NULL || parsed->conflict != 0) {
        // What runs now sees the inserts held back.
        failure = mongo_flush(mongo);
        if (failure != NULL) {
            connection->broken = mongo->broken;
            return failure;
        }
    }
    if (parsed->kind == S_UPDATE || parsed->kind == S_DELETE) {
        // Rows may go: references are found again.
        known_forget(mongo);
    }
    if (!writes || mongo->in_transaction) {
        if (writes) {
            mongo_writes++;
        }
        failure = mongo_statement(mongo, parsed, parameters, cells, columns, changed);
        connection->broken = mongo->broken;
        return failure;
    }
    // A write on its own: in a transaction of its own, all or nothing,
    // tried again when it meets another.
    for (int tries = 0;; tries++) {
        failure = mongo_enter(mongo);
        if (failure != NULL) {
            break;
        }
        mongo_begin(mongo);
        failure = mongo_statement(mongo, parsed, parameters, cells, columns, changed);
        bool again = false;
        if (failure == NULL) {
            failure = mongo_end(mongo, true);
            again = failure != NULL && strstr(failure, "(error 112)") != NULL;
        } else {
            again = mongo->poisoned != NULL && strstr(failure, "(error 112)") != NULL;
            free(mongo_end(mongo, false));
        }
        mongo_leave(mongo);
        if (!again || tries >= 50 || mongo->broken) {
            break;
        }
        free(failure);
        failure = NULL;
        cells_free(cells);
        *columns = 0;
        *changed = 0;
        struct timespec pause = {0, (long)(1 + tries % 8) * 1000 * 1000};
        nanosleep(&pause, NULL);
    }
    connection->broken = mongo->broken;
    return failure;
}

// ----- The schema ---------------------------------------------------------------------------
//
// A collection is described in lines, as the `mongo` backend writes the
// expected description (with the `#` lines of `mongo_meta_parse`, which are
// not compared):
//
//     collection <name>
//     field <collection>.<name> <bsonType or types joined by |> required|optional
//     unique <collection> <field>,<field>

static void describe_validator(Text *out, const char *collection, const unsigned char *options) {
    BsonIter validator;
    BsonIter schema;
    if (!bson_find(options, "validator", &validator) || validator.type != 0x03 ||
        !bson_find(validator.value, "$jsonSchema", &schema) || schema.type != 0x03) {
        return;
    }
    BsonIter properties;
    BsonIter required;
    bool has_required = bson_find(schema.value, "required", &required) && required.type == 0x04;
    if (!bson_find(schema.value, "properties", &properties) || properties.type != 0x03) {
        return;
    }
    BsonIter property;
    bson_iter_start(&property, properties.value);
    while (bson_next(&property)) {
        if (property.type != 0x03) {
            continue;
        }
        Text types = {0};
        BsonIter type;
        if (bson_find(property.value, "bsonType", &type)) {
            if (type.type == 0x02) {
                text_add_c(&types, bson_text(&type));
            } else if (type.type == 0x04) {
                BsonIter each;
                bson_iter_start(&each, type.value);
                while (bson_next(&each)) {
                    if (bson_text(&each) != NULL) {
                        text_add_c(&types, types.length > 0 ? "|" : "");
                        text_add_c(&types, bson_text(&each));
                    }
                }
            }
        }
        bool needed = false;
        if (has_required) {
            BsonIter each;
            bson_iter_start(&each, required.value);
            while (bson_next(&each)) {
                needed = needed ||
                         (bson_text(&each) != NULL && strcmp(bson_text(&each), property.key) == 0);
            }
        }
        char *line = text_format("field %s.%s %s %s\n", collection, property.key,
                                 types.bytes != NULL ? types.bytes : "any",
                                 needed ? "required" : "optional");
        text_add_c(out, line);
        free(line);
        free(types.bytes);
    }
}

static char *describe_indexes(Mongo *mongo, Text *out, const char *collection) {
    Bson command = {0};
    bson_open(&command);
    bson_string(&command, "listIndexes", collection);
    const unsigned char *reply = NULL;
    char *failure = mongo_run(mongo, &command, &reply, NULL, false);
    if (failure != NULL) {
        return failure;
    }
    BsonIter cursor;
    BsonIter batch;
    if (!bson_find(reply, "cursor", &cursor) || cursor.type != 0x03 ||
        !bson_find(cursor.value, "firstBatch", &batch)) {
        return NULL;
    }
    BsonIter index;
    bson_iter_start(&index, batch.value);
    while (bson_next(&index)) {
        BsonIter unique;
        BsonIter key;
        if (index.type != 0x03 || !bson_find(index.value, "unique", &unique) ||
            unique.type != 0x08 || unique.value[0] == 0 || !bson_find(index.value, "key", &key) ||
            key.type != 0x03) {
            continue;
        }
        Text fields = {0};
        BsonIter field;
        bson_iter_start(&field, key.value);
        while (bson_next(&field)) {
            text_add_c(&fields, fields.length > 0 ? "," : "");
            text_add_c(&fields, field.key);
        }
        char *line = text_format("unique %s %s\n", collection, fields.bytes != NULL ? fields.bytes : "");
        text_add_c(out, line);
        free(line);
        free(fields.bytes);
    }
    return NULL;
}

// The lines of `text` that are not `#` lines or empty.
static size_t description_lines(char *text, char ***lines) {
    char **all = NULL;
    size_t count = split_in_place(text, '\n', &all);
    size_t kept = 0;
    for (size_t index = 0; index < count; index++) {
        if (all[index][0] != '#' && all[index][0] != '\0') {
            all[kept++] = all[index];
        }
    }
    *lines = all;
    return kept;
}

static char *mongo_compare(Connection *connection, const char *schema, const char *name,
                           bool *empty) {
    Mongo *mongo = connection->handle;
    char *creation = schema_section(schema, DRIVER_MONGO);
    if (creation[0] == '!') {
        // The schema uses parts MongoDB has not got (raw SQL, views,
        // triggers): the compiler left it out, naming them.
        char *message = text_format("%s cannot be kept on MongoDB: %s", name, creation + 1);
        free(creation);
        return message;
    }
    free(creation);
    char *expected = schema_section(schema, SECTION_EXPECTED(DRIVER_MONGO));
    mongo_meta_set(mongo->owner, expected);
    MongoMeta *meta = mongo_meta(mongo);
    *empty = false;
    Bson command = {0};
    bson_open(&command);
    bson_int32(&command, "listCollections", 1);
    const unsigned char *reply = NULL;
    char *failure = mongo_run(mongo, &command, &reply, NULL, false);
    if (failure != NULL) {
        char *message = text_format("cannot read the schema of %s: %s", name, failure);
        free(failure);
        free(expected);
        return message;
    }
    // The collections of the schema that exist, with their options.
    Text found = {0};
    Text collections = {0};
    BsonIter cursor;
    BsonIter batch;
    size_t existing = 0;
    if (bson_find(reply, "cursor", &cursor) && cursor.type == 0x03 &&
        bson_find(cursor.value, "firstBatch", &batch)) {
        BsonIter each;
        bson_iter_start(&each, batch.value);
        while (bson_next(&each)) {
            BsonIter field;
            if (each.type != 0x03 || !bson_find(each.value, "name", &field) ||
                bson_text(&field) == NULL || meta_table(meta, bson_text(&field)) == NULL) {
                continue;
            }
            const char *collection = bson_text(&field);
            existing++;
            char *line = text_format("collection %s\n", collection);
            text_add_c(&found, line);
            free(line);
            text_add_c(&collections, collection);
            text_add_c(&collections, "\n");
            BsonIter options;
            if (bson_find(each.value, "options", &options) && options.type == 0x03) {
                describe_validator(&found, collection, options.value);
            }
        }
    }
    char **names = NULL;
    size_t name_count = collections.bytes != NULL ? split_in_place(collections.bytes, '\n', &names)
                                                  : 0;
    for (size_t index = 0; index < name_count && failure == NULL; index++) {
        if (names[index][0] != '\0') {
            failure = describe_indexes(mongo, &found, names[index]);
        }
    }
    free(names);
    free(collections.bytes);
    if (failure != NULL) {
        char *message = text_format("cannot read the schema of %s: %s", name, failure);
        free(failure);
        failure = message;
    } else if (existing == 0) {
        *empty = true;
    } else {
        char *found_copy = copy_text(found.bytes != NULL ? found.bytes : "");
        char *expected_copy = copy_text(expected);
        char **found_lines = NULL;
        char **expected_lines = NULL;
        size_t found_count = description_lines(found_copy, &found_lines);
        size_t expected_count = description_lines(expected_copy, &expected_lines);
        const char *missing = NULL;
        const char *extra = NULL;
        for (size_t index = 0; index < expected_count && missing == NULL; index++) {
            if (!has_line(found_lines, found_count, expected_lines[index])) {
                missing = expected_lines[index];
            }
        }
        for (size_t index = 0; index < found_count && extra == NULL; index++) {
            if (!has_line(expected_lines, expected_count, found_lines[index])) {
                extra = found_lines[index];
            }
        }
        if (missing != NULL) {
            failure = text_format(
                "the database does not match the schema declared for %s: it has no %s", name,
                missing);
        } else if (extra != NULL) {
            failure = text_format("the database does not match the schema declared for %s: it "
                                  "has %s, which the schema does not declare",
                                  name, extra);
        }
        free(found_lines);
        free(expected_lines);
        free(found_copy);
        free(expected_copy);
    }
    free(found.bytes);
    free(expected);
    return failure;
}

// Runs each of `script`'s statements, separated by `separator`.
static char *mongo_script(Connection *connection, const char *script, const char *separator) {
    char *failure = NULL;
    const char *at = script;
    size_t length = strlen(separator);
    while (failure == NULL && *at != '\0') {
        const char *end = strstr(at, separator);
        size_t size = end != NULL ? (size_t)(end - at) : strlen(at);
        char *statement = allocate_bytes(size + 1);
        memcpy(statement, at, size);
        statement[size] = '\0';
        bool blank = true;
        for (char *each = statement; *each != '\0'; each++) {
            blank = blank && isspace((unsigned char)*each);
        }
        if (!blank) {
            failure = driver_command(connection, statement);
        }
        free(statement);
        at += size;
        if (end != NULL) {
            at += length;
        }
    }
    return failure;
}

static char *mongo_create(Connection *connection, const char *schema, const char *name,
                          const char *also) {
    char *creation = schema_section(schema, DRIVER_MONGO);
    char *failure = mongo_script(connection, creation, "\x1f");
    free(creation);
    if (failure == NULL && also != NULL) {
        failure = mongo_script(connection, also, ";\n");
    }
    if (failure != NULL) {
        char *message = text_format("cannot create the collections of %s: %s", name, failure);
        free(failure);
        return message;
    }
    return NULL;
}

// ----- Vector indexes kept by the program (vectors.c) ---------------------------------------
//
// MongoDB tells of every change to a collection through a change stream
// (which needs a replica set, as transactions do). Each index keeps a
// connection of its own with the collection's stream open: a search first
// asks it for the changes since the last search (a `getMore` that does not
// wait), reads the vectors of the documents changed, and takes them into
// the graph. A stream that fails (its history gone, the connection lost)
// makes the graph be built again, the stream opened before the documents
// are read so that no change is missed.
//
// The stream only tells of committed changes: inside a transaction that
// wrote, a search reads every document.

// The command's cursor: its first batch (copied) and its id.
static char *mongo_vector_cursor(Mongo *mongo, Bson *command, unsigned char **batch,
                                 int64_t *cursor_id) {
    const unsigned char *reply = NULL;
    int code = 0;
    char *failure = mongo_run(mongo, command, &reply, &code, false);
    if (failure != NULL) {
        return failure;
    }
    BsonIter cursor;
    BsonIter rows;
    if (!bson_find(reply, "cursor", &cursor) || cursor.type != 0x03 ||
        (!bson_find(cursor.value, "firstBatch", &rows) &&
         !bson_find(cursor.value, "nextBatch", &rows))) {
        return copy_text("MongoDB answered a query with no cursor");
    }
    size_t length = bson_read_32(rows.value);
    *batch = allocate_bytes(length);
    memcpy(*batch, rows.value, length);
    BsonIter id;
    *cursor_id = bson_find(cursor.value, "id", &id) ? bson_integer(&id) : 0;
    return NULL;
}

// Lets go of the index's stream and its connection.
static void mongo_vector_close(VectorIndex *index) {
    Connection *stream = index->stream;
    if (stream == NULL) {
        return;
    }
    Mongo *mongo = stream->handle;
    if (index->cursor != 0 && mongo != NULL && !mongo->broken) {
        Bson command = {0};
        bson_open(&command);
        bson_string(&command, "killCursors", index->table);
        bson_array(&command, "cursors");
        bson_int64(&command, "0", index->cursor);
        bson_close(&command);
        const unsigned char *reply = NULL;
        free(mongo_run(mongo, &command, &reply, NULL, false));
    }
    mongo_disconnect(stream);
    free(stream);
    index->stream = NULL;
    index->cursor = 0;
}

// Opens a connection of the index's own and the collection's change stream
// on it, from now.
static char *mongo_vector_open(Database *database, VectorIndex *index) {
    mongo_vector_close(index);
    Connection *stream = allocate_bytes(sizeof(Connection));
    memset(stream, 0, sizeof(Connection));
    stream->driver = DRIVER_MONGO;
    stream->database = database;
    char *failure = mongo_connect(database, stream);
    if (failure != NULL) {
        free(stream);
        return failure;
    }
    index->stream = stream;
    Bson command = {0};
    bson_open(&command);
    bson_string(&command, "aggregate", index->table);
    bson_array(&command, "pipeline");
    bson_document(&command, "0");
    bson_document(&command, "$changeStream");
    bson_close(&command);
    bson_close(&command);
    bson_document(&command, "1");
    bson_document(&command, "$project");
    bson_int32(&command, "documentKey", 1);
    bson_close(&command);
    bson_close(&command);
    bson_close(&command);
    bson_document(&command, "cursor");
    bson_int32(&command, "batchSize", 0);
    bson_close(&command);
    unsigned char *batch = NULL;
    failure = mongo_vector_cursor(stream->handle, &command, &batch, &index->cursor);
    free(batch);
    if (failure == NULL && index->cursor == 0) {
        failure = copy_text("MongoDB gave a change stream no cursor");
    }
    if (failure != NULL) {
        mongo_vector_close(index);
    }
    return failure;
}

#define MONGO_VECTOR_CHANGES 10000

// The ids of the documents changed since the stream was last read, without
// waiting for more. `*more`: there were more than one batch holds.
static char *mongo_vector_poll(VectorIndex *index, int64_t **ids, size_t *count, bool *more) {
    Mongo *mongo = ((Connection *)index->stream)->handle;
    Bson command = {0};
    bson_open(&command);
    bson_int64(&command, "getMore", index->cursor);
    bson_string(&command, "collection", index->table);
    bson_int32(&command, "batchSize", MONGO_VECTOR_CHANGES);
    bson_int32(&command, "maxTimeMS", 0);
    unsigned char *batch = NULL;
    int64_t cursor_id = 0;
    char *failure = mongo_vector_cursor(mongo, &command, &batch, &cursor_id);
    if (failure != NULL) {
        return failure;
    }
    *count = 0;
    *ids = NULL;
    BsonIter row;
    bson_iter_start(&row, batch);
    while (bson_next(&row)) {
        BsonIter key;
        BsonIter id;
        if (row.type == 0x03 && bson_find(row.value, "documentKey", &key) && key.type == 0x03 &&
            bson_find(key.value, "_id", &id)) {
            *ids = realloc(*ids, (*count + 1) * sizeof(int64_t));
            if (*ids == NULL) {
                out_of_memory();
            }
            (*ids)[(*count)++] = bson_integer(&id);
        }
    }
    free(batch);
    *more = *count >= MONGO_VECTOR_CHANGES;
    if (cursor_id == 0) {
        index->cursor = 0;
        free(*ids);
        *ids = NULL;
        return copy_text("MongoDB closed the change stream");
    }
    return NULL;
}

// Reads the vectors of `collection`'s documents (those of `ids`, or all
// when NULL) into `graph`; a document of `ids` not found, or without a
// vector, leaves it.
typedef struct MongoVectors {
    // Each row: its id, then its vector (NULL: none, so taken out).
    int64_t *ids;
    double **vectors;
    int64_t *sizes;
    size_t count;
} MongoVectors;

static void mongo_vectors_add(MongoVectors *rows, int64_t id, const double *numbers, int64_t size) {
    rows->ids = realloc(rows->ids, (rows->count + 1) * sizeof(int64_t));
    rows->vectors = realloc(rows->vectors, (rows->count + 1) * sizeof(double *));
    rows->sizes = realloc(rows->sizes, (rows->count + 1) * sizeof(int64_t));
    if (rows->ids == NULL || rows->vectors == NULL || rows->sizes == NULL) {
        out_of_memory();
    }
    double *copy = NULL;
    if (numbers != NULL && size > 0) {
        copy = malloc((size_t)size * sizeof(double));
        if (copy == NULL) {
            out_of_memory();
        }
        memcpy(copy, numbers, (size_t)size * sizeof(double));
    }
    rows->ids[rows->count] = id;
    rows->vectors[rows->count] = copy;
    rows->sizes[rows->count] = size;
    rows->count++;
}

// Takes the rows read into `graph` (unless NULL), and lets go of them.
static void mongo_vectors_apply(MongoVectors *rows, Hnsw *graph) {
    for (size_t at = 0; at < rows->count; at++) {
        if (graph == NULL) {
        } else if (rows->vectors[at] == NULL) {
            hnsw_remove(graph, rows->ids[at]);
        } else {
            hnsw_add(graph, rows->ids[at], rows->vectors[at], rows->sizes[at]);
        }
        free(rows->vectors[at]);
    }
    free(rows->ids);
    free(rows->vectors);
    free(rows->sizes);
    memset(rows, 0, sizeof(MongoVectors));
}

static char *mongo_vector_read(Mongo *mongo, const char *collection, const char *column,
                               const int64_t *ids, size_t count, MongoVectors *graph) {
    Bson command = {0};
    bson_open(&command);
    bson_string(&command, "aggregate", collection);
    bson_array(&command, "pipeline");
    char item[16];
    int stage = 0;
    if (ids != NULL) {
        bson_document(&command, bson_index(stage++, item));
        bson_document(&command, "$match");
        bson_document(&command, "_id");
        bson_array(&command, "$in");
        for (size_t at = 0; at < count; at++) {
            bson_int64(&command, bson_index((int)at, item), ids[at]);
        }
        bson_close(&command);
        bson_close(&command);
        bson_close(&command);
        bson_close(&command);
    }
    bson_document(&command, bson_index(stage++, item));
    bson_document(&command, "$project");
    bson_int32(&command, column, 1);
    bson_close(&command);
    bson_close(&command);
    bson_close(&command);
    bson_document(&command, "cursor");
    bson_close(&command);
    // Rows found, to know those gone.
    bool *found = ids != NULL ? calloc(count + 1, sizeof(bool)) : NULL;
    double *numbers = NULL;
    size_t room = 0;
    char *failure = NULL;
    Bson *next = &command;
    Bson more = {0};
    for (;;) {
        unsigned char *batch = NULL;
        int64_t cursor_id = 0;
        failure = mongo_vector_cursor(mongo, next, &batch, &cursor_id);
        if (failure != NULL) {
            break;
        }
        BsonIter row;
        bson_iter_start(&row, batch);
        while (bson_next(&row)) {
            BsonIter id;
            if (row.type != 0x03 || !bson_find(row.value, "_id", &id)) {
                continue;
            }
            int64_t key = bson_integer(&id);
            if (found != NULL) {
                for (size_t at = 0; at < count; at++) {
                    if (ids[at] == key) {
                        found[at] = true;
                    }
                }
            }
            BsonIter vector;
            if (!bson_find(row.value, column, &vector) || vector.type != 0x04) {
                mongo_vectors_add(graph, key, NULL, 0);
                continue;
            }
            size_t size = 0;
            BsonIter number;
            bson_iter_start(&number, vector.value);
            while (bson_next(&number)) {
                if (size == room) {
                    room = room == 0 ? 64 : room * 2;
                    numbers = realloc(numbers, room * sizeof(double));
                    if (numbers == NULL) {
                        out_of_memory();
                    }
                }
                double value = 0;
                if (!bson_number(&number, &value)) {
                    value = NAN;
                }
                numbers[size++] = value;
            }
            mongo_vectors_add(graph, key, size > 0 ? numbers : NULL, (int64_t)size);
        }
        free(batch);
        if (cursor_id == 0) {
            break;
        }
        more = (Bson){0};
        bson_open(&more);
        bson_int64(&more, "getMore", cursor_id);
        bson_string(&more, "collection", collection);
        next = &more;
    }
    if (failure == NULL && found != NULL) {
        for (size_t at = 0; at < count; at++) {
            if (!found[at]) {
                mongo_vectors_add(graph, ids[at], NULL, 0);
            }
        }
    }
    free(found);
    free(numbers);
    return failure;
}

// Builds the graph from every document, the stream opened first: a change
// made while the documents are read is taken in at the next search (one
// taken twice is harmless).
static char *mongo_vector_build(Database *database, VectorIndex *index) {
    char *failure = mongo_vector_open(database, index);
    if (failure != NULL) {
        return failure;
    }
    Mongo *mongo = ((Connection *)index->stream)->handle;
    MongoVectors rows = {0};
    failure = mongo_vector_read(mongo, index->table, index->column, NULL, 0, &rows);
    Hnsw graph;
    hnsw_init(&graph, index->kind);
    mongo_vectors_apply(&rows, failure == NULL ? &graph : NULL);
    if (failure != NULL) {
        hnsw_free(&graph);
        mongo_vector_close(index);
        return failure;
    }
    pthread_rwlock_wrlock(&index->lock);
    hnsw_free(&index->graph);
    index->graph = graph;
    index->built = true;
    pthread_rwlock_unlock(&index->lock);
    return NULL;
}

// Brings the graph up to date with the collection's change stream. A graph
// not built, or whose stream is lost, is built in the background
// (`vector_index_build_later`, sql.c), searches reading every document
// meanwhile.
static char *mongo_vector_sync(Database *database, VectorIndex *index) {
    if (!index->built || index->stream == NULL || vector_index_worn(index) ||
        atomic_load_explicit(&index->building, memory_order_acquire)) {
        vector_index_build_later(database, index);
        return copy_text("the index is being built");
    }
    pthread_mutex_lock(&index->syncing);
    // A build may have closed the stream while this waited.
    if (!index->built || index->stream == NULL) {
        pthread_mutex_unlock(&index->syncing);
        vector_index_build_later(database, index);
        return copy_text("the index is being built");
    }
    int64_t *ids = NULL;
    size_t count = 0;
    bool more = false;
    char *failure = mongo_vector_poll(index, &ids, &count, &more);
    if (failure != NULL || more || count > VECTOR_SYNC_INLINE) {
        // Its history gone, the connection lost, or many changes (documents
        // loaded in bulk): built again, in the background (the changes read
        // are in the documents it reads).
        free(ids);
        free(failure);
        pthread_rwlock_wrlock(&index->lock);
        index->built = false;
        pthread_rwlock_unlock(&index->lock);
        pthread_mutex_unlock(&index->syncing);
        vector_index_build_later(database, index);
        return copy_text("the index is being built");
    }
    if (count > 0) {
        Mongo *mongo = ((Connection *)index->stream)->handle;
        MongoVectors rows = {0};
        failure = mongo_vector_read(mongo, index->table, index->column, ids, count, &rows);
        pthread_rwlock_wrlock(&index->lock);
        mongo_vectors_apply(&rows, failure == NULL ? &index->graph : NULL);
        pthread_rwlock_unlock(&index->lock);
        if (failure != NULL) {
            mongo_vector_close(index);
        }
    }
    free(ids);
    pthread_mutex_unlock(&index->syncing);
    return failure;
}

typedef struct MongoVectorRun {
    Connection *connection;
    List *parameters;
    Expected *expected;
} MongoVectorRun;

static char *mongo_execute(Connection *connection, const char *statement, List *parameters,
                           Expected *expected, Cells *cells, int64_t *columns, int64_t *changed);

static char *mongo_vector_run(void *context, const char *narrowed, Cells *cells, int64_t *columns,
                              int64_t *changed) {
    MongoVectorRun *run = context;
    return mongo_execute(run->connection, narrowed, run->parameters, run->expected, cells, columns,
                         changed);
}

// A search by an indexed vector column, on the documents the graph
// proposes: false when the index cannot serve it.
static bool mongo_vector_search(Connection *connection, const char *statement, List *parameters,
                                Expected *expected, Cells *cells, int64_t *columns,
                                int64_t *changed, char **failure) {
    Mongo *mongo = connection->handle;
    Database *database = connection->database;
    VectorSearch search;
    if (database == NULL || database->vectors == NULL || vector_nearest != NULL ||
        !vector_search_read(statement, &search)) {
        return false;
    }
    VectorIndex *index =
        vector_index_find(database->vectors, search.table, search.column, search.kind);
    double *numbers = NULL;
    int64_t dims = 0;
    if (index == NULL || !vector_search_query(&search, parameters, &numbers, &dims)) {
        return false;
    }
    // A transaction's own writes are not in the stream until it commits.
    if (mongo->in_transaction && mongo_writes != mongo->writes_at_begin) {
        return false;
    }
    char *error = mongo_vector_sync(database, index);
    if (error != NULL) {
        if (sql_log()) {
            fprintf(stderr, "sql %s: the vector index of %s.%s is not used: %s\n",
                    database->name, index->table, index->column, error);
        }
        free(error);
        return false;
    }
    char *condition = text_format("destrier_nearest(%s\"id\")", search.qualifier);
    char *narrowed = vector_search_narrowed(statement, &search, condition);
    free(condition);
    MongoVectorRun run = {connection, parameters, expected};
    bool served = vector_search_run(database, index, &search, numbers, dims, NULL, 0, narrowed,
                                    mongo_vector_run, &run, cells, columns, changed, failure);
    free(narrowed);
    return served;
}
