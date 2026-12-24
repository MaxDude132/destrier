// Tables kept in Redis (spec item 157): one more database driver of sql.c,
// over the RESP client of redis.c (this file is included at its end, in
// programs that use the `sql` module).
//
// The statements are the SQL every backend shares, read once per text by
// the parser of statements.c. Redis runs no query of its own, so this driver runs them: it
// narrows the rows to read with Redis's sets and sorted sets, reads them,
// and works the rest out itself (conditions with SQL's three values,
// joins, subqueries, order, limits).
//
// How a table is kept, for a table `t`:
//
//     t:t:<id>            a hash: each column's value as the runtime's
//                         tagged text (`i12`, `tAda`), null ones left out,
//                         and `#` so that a row of nulls still exists
//     t:t:ids             a sorted set of the rows' ids (scored by id)
//     t:t:next            the last id given, counted with INCR
//     t:t:v:<col>:<value> a set of the ids of the rows holding that value
//                         (`n` for null), for every column but vectors
//     t:t:n:<col>         a sorted set of the ids, scored by the column's
//                         value, for Int and Float columns
//
// A condition `col = value`, `col IN (...)`, `col IS NULL`, a range on a
// number or on the id, or `col IN (SELECT ...)` reads only the sets it
// names; the rows read are then checked against the whole condition.
//
// Atomic: a transaction's reads WATCH every key they read, its writes are
// held (with what they replaced) and sent at COMMIT in MULTI/EXEC; EXEC
// failing means another client changed what it read, and the atomic block
// runs again. A write outside a transaction does the same on its own. The
// counters of ids are counted at once, outside the transaction, as SQL
// databases count theirs.
//
// The schema: the `#` lines of the description (statements.c's
// `schema_meta_parse`) give each table's columns, defaults, references and
// unique keys, which this driver enforces. The description itself is kept
// in `destrier:schema:<database>` and compared at connecting. Creating a
// table needs no command; a migration drops and renames tables and their
// fields, and gives rows the fields added (`rt_schema_command`); the
// indexes of a table are made again after its rows changed shape.

#define RT_TRIES 100

typedef struct RtRow {
    int64_t key;
    size_t count;
    // Both of `capacity`, in the row's own allocation (`inside`) until it
    // gets more fields than it was made for.
    char **names;
    String **values;
    size_t capacity;
    bool inside;
    // The bytes of the names it was made with, behind those.
    char *texts;
    char *texts_end;
} RtRow;

typedef struct RtChange {
    char *table;
    int64_t key;
    // The row as Redis has it (NULL: none), and as the transaction left it
    // (NULL: deleted).
    RtRow *original;
    RtRow *current;
    // Inserted with an id given by hand (see `rt_next_id`).
    bool handmade;
} RtChange;

typedef struct RtSavepoint {
    char name[32];
    // The length of the journal when it was made: going back to it undoes
    // the entries after.
    size_t journal;
} RtSavepoint;

// One step of the changes of a transaction, to undo: the change at `index`
// was added (`added`), or its `current` was `previous`.
typedef struct RtUndo {
    size_t index;
    RtRow *previous;
    bool added;
} RtUndo;

typedef struct RtConn {
    Redis *redis;
    Database *owner;
    bool in_transaction;
    bool watching;
    bool broken;
    // A migration changed keys in this transaction: its reads are not
    // watched, since it changed what they would watch.
    bool migrating;
    RtChange *changes;
    size_t change_count;
    size_t change_capacity;
    // The changes by table and key: positions in `changes` plus one, 0 for
    // none (open addressing, a power of two long).
    size_t *change_slots;
    size_t slot_capacity;
    // What undoes each change since the transaction began, newest last: a
    // failed statement and a savepoint gone back to undo theirs, so that
    // neither copies the changes (which made a long block quadratic).
    RtUndo *journal;
    size_t journal_count;
    size_t journal_capacity;
    // The keys watched since the last EXEC, UNWATCH or DISCARD, each sent
    // once (Redis looks through a client's watched keys at every WATCH).
    char **watched;
    size_t watched_count;
    size_t watched_capacity;
    RtSavepoint savepoints[64];
    int savepoint_count;
    RtRow **rows;
    size_t row_count;
    size_t row_capacity;
    // Who this connection is, in the lock of a block running alone and
    // the list of running transactions; whether it holds the lock, and is
    // listed.
    char id[40];
    bool alone;
    bool entered;
    // Tables whose rows a migration reshaped: their indexes are made again
    // once the new description is known.
    char **reshaped;
    size_t reshaped_count;
} RtConn;

typedef struct RtResult {
    size_t columns;
    char **names;
    String **cells;
    size_t rows;
    size_t capacity;
} RtResult;

typedef struct RtCached {
    Select *select;
    RtResult *result;
} RtCached;

// The values of an `IN (...)` list made of known values (parameters and
// literals), worked out once per statement and sorted, so that each row
// checked against it is a binary search instead of a walk of the list.
typedef struct RtInList {
    Node *node;
    String **sorted;
    size_t count;
    bool has_null;
} RtInList;

typedef struct Rt {
    RtConn *conn;
    SchemaMeta *meta;
    List *parameters;
    jmp_buf *fail;
    char *failure;
    // Reads are watched: in a transaction, or a write's.
    bool watch;
    RtRow *excluded;
    RtCached *cached;
    size_t cached_count;
    RtInList *in_lists;
    size_t in_list_count;
    // The values of the row being inserted, released when it fails.
    String **inserting;
    size_t inserting_count;
} Rt;

static _Noreturn void rt_fail(Rt *rt, char *message) {
    rt->failure = message;
    destrier_longjmp(*rt->fail, 1);
}

// ----- Rows ----------------------------------------------------------------------------

// A row with room for `fields` fields and `text` bytes of their names.
static RtRow *rt_row_sized(RtConn *conn, int64_t key, size_t fields, size_t text) {
    RtRow *row = malloc(sizeof(RtRow) + fields * (sizeof(char *) + sizeof(String *)) + text);
    if (row == NULL) {
        out_of_memory();
    }
    row->count = 0;
    row->capacity = fields;
    row->inside = true;
    row->names = (char **)(row + 1);
    row->values = (String **)(row->names + fields);
    row->texts = (char *)(row->values + fields);
    row->texts_end = row->texts + text;
    row->key = key;
    if (conn->row_count == conn->row_capacity) {
        conn->row_capacity = conn->row_capacity == 0 ? 64 : conn->row_capacity * 2;
        conn->rows = realloc(conn->rows, conn->row_capacity * sizeof(RtRow *));
        if (conn->rows == NULL) {
            out_of_memory();
        }
    }
    conn->rows[conn->row_count++] = row;
    return row;
}

static RtRow *rt_row_new(RtConn *conn, int64_t key) {
    return rt_row_sized(conn, key, 8, 0);
}

// Adds a field the row does not have yet (`name` lives as long as the row,
// or is freed with it; `value` is the row's from now on).
static void rt_row_add(RtRow *row, char *name, String *value) {
    if (row->count == row->capacity) {
        size_t capacity = row->capacity < 8 ? 16 : row->capacity * 2;
        char **names = malloc(capacity * sizeof(char *));
        String **values = malloc(capacity * sizeof(String *));
        if (names == NULL || values == NULL) {
            out_of_memory();
        }
        memcpy(names, row->names, row->count * sizeof(char *));
        memcpy(values, row->values, row->count * sizeof(String *));
        if (!row->inside) {
            free(row->names);
            free(row->values);
        }
        row->names = names;
        row->values = values;
        row->capacity = capacity;
        row->inside = false;
    }
    row->names[row->count] = name;
    row->values[row->count++] = value;
}

// Sets `name` to `value` (retained by the row).
static void rt_row_set(RtRow *row, const char *name, String *value) {
    destrier_retain(value);
    for (size_t index = 0; index < row->count; index++) {
        if (strcmp(row->names[index], name) == 0) {
            destrier_release(row->values[index]);
            row->values[index] = value;
            return;
        }
    }
    rt_row_add(row, copy_text(name), value);
}

// The value of `name` in `row`, or NULL when it has none (null).
static String *rt_row_get(RtRow *row, const char *name) {
    if (row == NULL) {
        return NULL;
    }
    for (size_t index = 0; index < row->count; index++) {
        if (strcmp(row->names[index], name) == 0) {
            return row->values[index];
        }
    }
    return NULL;
}

static RtRow *rt_row_copy(RtConn *conn, RtRow *row) {
    RtRow *copy = rt_row_new(conn, row->key);
    for (size_t index = 0; index < row->count; index++) {
        rt_row_set(copy, row->names[index], row->values[index]);
    }
    return copy;
}

static void rt_row_free(RtRow *row) {
    for (size_t index = 0; index < row->count; index++) {
        // Not those behind the row, freed with it.
        if (row->names[index] < row->texts || row->names[index] >= row->texts_end) {
            free(row->names[index]);
        }
        destrier_release(row->values[index]);
    }
    if (!row->inside) {
        free(row->names);
        free(row->values);
    }
    free(row);
}

// Ends what a transaction (or a statement on its own) held.
static void rt_forget(RtConn *conn) {
    for (size_t index = 0; index < conn->change_count; index++) {
        free(conn->changes[index].table);
    }
    conn->change_count = 0;
    if (conn->change_slots != NULL) {
        memset(conn->change_slots, 0, conn->slot_capacity * sizeof(size_t));
    }
    conn->journal_count = 0;
    conn->savepoint_count = 0;
    for (size_t index = 0; index < conn->row_count; index++) {
        rt_row_free(conn->rows[index]);
    }
    conn->row_count = 0;
}

static uint64_t rt_change_hash(const char *table, int64_t key) {
    uint64_t hash = 1469598103934665603ULL;
    for (const unsigned char *at = (const unsigned char *)table; *at != '\0'; at++) {
        hash = (hash ^ *at) * 1099511628211ULL;
    }
    hash ^= (uint64_t)key * 0x9E3779B97F4A7C15ULL;
    return hash ^ (hash >> 29);
}

static void rt_slot_put(RtConn *conn, size_t position) {
    RtChange *change = &conn->changes[position];
    size_t mask = conn->slot_capacity - 1;
    size_t slot = (size_t)rt_change_hash(change->table, change->key) & mask;
    while (conn->change_slots[slot] != 0) {
        slot = (slot + 1) & mask;
    }
    conn->change_slots[slot] = position + 1;
}

// Makes the slots again for the changes there are (growing them first
// when `wanted` changes would fill more than half).
static void rt_slots_rebuild(RtConn *conn, size_t wanted) {
    if (wanted * 2 > conn->slot_capacity) {
        size_t capacity = conn->slot_capacity == 0 ? 64 : conn->slot_capacity;
        while (wanted * 2 > capacity) {
            capacity *= 2;
        }
        free(conn->change_slots);
        conn->change_slots = malloc(capacity * sizeof(size_t));
        if (conn->change_slots == NULL) {
            out_of_memory();
        }
        conn->slot_capacity = capacity;
    }
    memset(conn->change_slots, 0, conn->slot_capacity * sizeof(size_t));
    for (size_t index = 0; index < conn->change_count; index++) {
        rt_slot_put(conn, index);
    }
}

static RtChange *rt_change_find(RtConn *conn, const char *table, int64_t key) {
    if (conn->change_count == 0) {
        return NULL;
    }
    size_t mask = conn->slot_capacity - 1;
    size_t slot = (size_t)rt_change_hash(table, key) & mask;
    while (conn->change_slots[slot] != 0) {
        RtChange *change = &conn->changes[conn->change_slots[slot] - 1];
        if (change->key == key && strcmp(change->table, table) == 0) {
            return change;
        }
        slot = (slot + 1) & mask;
    }
    return NULL;
}

static void rt_journal_add(RtConn *conn, RtUndo undo) {
    if (conn->journal_count == conn->journal_capacity) {
        conn->journal_capacity = conn->journal_capacity == 0 ? 64 : conn->journal_capacity * 2;
        conn->journal = realloc(conn->journal, conn->journal_capacity * sizeof(RtUndo));
        if (conn->journal == NULL) {
            out_of_memory();
        }
    }
    conn->journal[conn->journal_count++] = undo;
}

// Records that the row `key` of `table` is now `current` (NULL: deleted);
// `original` is the row as Redis has it, when it was not changed before.
static void rt_change_put(RtConn *conn, const char *table, int64_t key, RtRow *original,
                          RtRow *current) {
    RtChange *change = rt_change_find(conn, table, key);
    if (change != NULL) {
        rt_journal_add(conn, (RtUndo){(size_t)(change - conn->changes), change->current, false});
        change->current = current;
        return;
    }
    if (conn->change_count == conn->change_capacity) {
        conn->change_capacity = conn->change_capacity == 0 ? 32 : conn->change_capacity * 2;
        conn->changes = realloc(conn->changes, conn->change_capacity * sizeof(RtChange));
        if (conn->changes == NULL) {
            out_of_memory();
        }
    }
    conn->changes[conn->change_count++] =
        (RtChange){copy_text(table), key, original, current, false};
    if ((conn->change_count) * 2 > conn->slot_capacity) {
        rt_slots_rebuild(conn, conn->change_count);
    } else {
        rt_slot_put(conn, conn->change_count - 1);
    }
    rt_journal_add(conn, (RtUndo){conn->change_count - 1, NULL, true});
}

// Undoes the changes recorded after the journal's first `mark` entries.
static void rt_undo(RtConn *conn, size_t mark) {
    bool removed = false;
    while (conn->journal_count > mark) {
        RtUndo undo = conn->journal[--conn->journal_count];
        if (undo.added) {
            // The newest change: every one added after it is undone already.
            free(conn->changes[undo.index].table);
            conn->change_count = undo.index;
            removed = true;
        } else {
            conn->changes[undo.index].current = undo.previous;
        }
    }
    if (removed) {
        rt_slots_rebuild(conn, conn->change_count);
    }
}

// ----- Values --------------------------------------------------------------------------

static String *rt_null(void) {
    return tagged_c('n', "");
}

static bool rt_is_null(const String *value) {
    return value == NULL || value->bytes[0] == 'n';
}

static bool rt_numeric(const String *value) {
    char tag = value->bytes[0];
    return tag == 'i' || tag == 'r' || tag == 'b';
}

static double rt_number(const String *value) {
    switch (value->bytes[0]) {
    case 'i':
        return (double)strtoll(value->bytes + 1, NULL, 10);
    case 'b':
        return value->bytes[1] == '1' ? 1 : 0;
    default:
        return strtod(value->bytes + 1, NULL);
    }
}

static String *rt_real(double number) {
    Text text = {0};
    real_text(&text, number);
    String *cell = tagged_c('r', text.bytes);
    free(text.bytes);
    return cell;
}

// The decimal digits of `number` written at `out` (room for 21 bytes, no
// terminating 0); their count. Rows and keys write ids by the thousand,
// so this replaces snprintf.
static size_t rt_digits(char *out, int64_t number) {
    char backward[24];
    size_t count = 0;
    uint64_t value = number < 0 ? (uint64_t)0 - (uint64_t)number : (uint64_t)number;
    do {
        backward[count++] = (char)('0' + value % 10);
        value /= 10;
    } while (value != 0);
    size_t length = 0;
    if (number < 0) {
        out[length++] = '-';
    }
    while (count > 0) {
        out[length++] = backward[--count];
    }
    return length;
}

static String *rt_integer(int64_t number) {
    char digits[24];
    size_t length = rt_digits(digits, number);
    return tagged('i', digits, length);
}

static String *rt_bool(bool value) {
    return tagged_c('b', value ? "1" : "0");
}

// A value as a column of `kind` keeps it: an Int in a Float column is a
// Float, text of a Date column is a Date. A new reference.
static String *rt_as_kind(String *value, char kind) {
    if (rt_is_null(value)) {
        return rt_null();
    }
    char tag = value->bytes[0];
    if (kind == 'r' && (tag == 'i' || tag == 'b')) {
        return rt_real(rt_number(value));
    }
    if (kind == 'r' && tag == 'r') {
        return rt_real(rt_number(value));
    }
    if (kind == 'b' && (tag == 'i' || tag == 'r')) {
        return rt_bool(rt_number(value) != 0);
    }
    if (strchr("tdsu", kind) != NULL && kind != tag && strchr("tdsu", tag) != NULL) {
        return tagged(kind, value->bytes + 1, (size_t)value->length - 1);
    }
    destrier_retain(value);
    return value;
}

// SQL's order of two values that are not null: numbers by value, before
// text, which is ordered by its bytes.
// The value of an Int cell ('i' and its decimal digits): the digits are
// read here, strtoll only for what is not plain digits that fit.
static inline int64_t rt_int_of(const String *cell) {
    const char *at = cell->bytes + 1;
    const char *end = cell->bytes + cell->length;
    bool negative = at < end && *at == '-';
    const char *digits = negative ? at + 1 : at;
    if (digits == end || end - digits > 18) {
        return strtoll(cell->bytes + 1, NULL, 10);
    }
    uint64_t value = 0;
    for (const char *each = digits; each < end; each++) {
        unsigned digit = (unsigned)(*each - '0');
        if (digit > 9) {
            return strtoll(cell->bytes + 1, NULL, 10);
        }
        value = value * 10 + digit;
    }
    return negative ? -(int64_t)value : (int64_t)value;
}

static int rt_order(const String *a, const String *b) {
    bool a_number = rt_numeric(a);
    bool b_number = rt_numeric(b);
    if (a_number && b_number) {
        if (a->bytes[0] == 'i' && b->bytes[0] == 'i') {
            int64_t x = rt_int_of(a);
            int64_t y = rt_int_of(b);
            return x < y ? -1 : x > y ? 1 : 0;
        }
        double x = rt_number(a);
        double y = rt_number(b);
        return x < y ? -1 : x > y ? 1 : 0;
    }
    if (a_number != b_number) {
        return a_number ? -1 : 1;
    }
    size_t length_a = (size_t)a->length - 1;
    size_t length_b = (size_t)b->length - 1;
    int found = memcmp(a->bytes + 1, b->bytes + 1, length_a < length_b ? length_a : length_b);
    if (found != 0) {
        return found < 0 ? -1 : 1;
    }
    return length_a < length_b ? -1 : length_a > length_b ? 1 : 0;
}

// The order of rows: null first.
static int rt_sort_order(const String *a, const String *b) {
    bool a_null = rt_is_null(a);
    bool b_null = rt_is_null(b);
    if (a_null || b_null) {
        return a_null && b_null ? 0 : a_null ? -1 : 1;
    }
    return rt_order(a, b);
}

// Whether a condition's value holds: 1, 0, or -1 for null.
static int rt_truth(const String *value) {
    if (rt_is_null(value)) {
        return -1;
    }
    if (rt_numeric(value)) {
        return rt_number(value) != 0;
    }
    return 0;
}

static String *rt_truth_value(int truth) {
    return truth < 0 ? rt_null() : rt_bool(truth == 1);
}

// The text of a value, for `||`.
static void rt_text_of(Text *out, const String *value) {
    if (value->bytes[0] == 'b') {
        text_add_c(out, value->bytes[1] == '1' ? "1" : "0");
        return;
    }
    text_add(out, value->bytes + 1, (size_t)value->length - 1);
}

// SQL's LIKE: `%` any text, `_` one character, `\` taking the next as it is.
static bool rt_like(const char *text, const char *text_end, const char *pattern,
                    const char *pattern_end) {
    while (pattern < pattern_end) {
        char letter = *pattern;
        if (letter == '%') {
            while (pattern < pattern_end && *pattern == '%') {
                pattern++;
            }
            if (pattern == pattern_end) {
                return true;
            }
            for (const char *at = text; at <= text_end; at++) {
                if (rt_like(at, text_end, pattern, pattern_end)) {
                    return true;
                }
            }
            return false;
        }
        if (text >= text_end) {
            return false;
        }
        if (letter == '_') {
            text++;
            while (text < text_end && (*(const unsigned char *)text & 0xC0) == 0x80) {
                text++;
            }
            pattern++;
            continue;
        }
        if (letter == '\\' && pattern + 1 < pattern_end) {
            pattern++;
            letter = *pattern;
        }
        if (*text != letter) {
            return false;
        }
        text++;
        pattern++;
    }
    return text == text_end;
}

// Lower or upper case: ASCII letters, and those of Latin-1 (À to Þ).
static String *rt_case(const String *value, bool lower) {
    String *out = tagged(value->bytes[0], value->bytes + 1, (size_t)value->length - 1);
    unsigned char *bytes = (unsigned char *)out->bytes + 1;
    size_t length = (size_t)out->length - 1;
    for (size_t index = 0; index < length; index++) {
        unsigned char letter = bytes[index];
        if (lower && letter >= 'A' && letter <= 'Z') {
            bytes[index] = (unsigned char)(letter + 32);
        } else if (!lower && letter >= 'a' && letter <= 'z') {
            bytes[index] = (unsigned char)(letter - 32);
        } else if (letter == 0xC3 && index + 1 < length) {
            unsigned char next = bytes[index + 1];
            if (lower && next >= 0x80 && next <= 0x9E && next != 0x97) {
                bytes[index + 1] = (unsigned char)(next + 0x20);
            } else if (!lower && next >= 0xA0 && next <= 0xBE && next != 0xB7) {
                bytes[index + 1] = (unsigned char)(next - 0x20);
            }
            index++;
        }
    }
    return out;
}

// ----- Talking to Redis ----------------------------------------------------------------

static RdReply *rt_read(Rt *rt) {
    RdReply *reply = rd_read(rt->conn->redis);
    if (reply == NULL) {
        rt->conn->broken = true;
        rt_fail(rt, copy_text("the connection to Redis broke"));
    }
    return reply;
}

static void rt_flush(Rt *rt) {
    if (!rd_flush(rt->conn->redis)) {
        rt->conn->broken = true;
        rt_fail(rt, copy_text("the connection to Redis broke"));
    }
}

// Sends one command and gives its reply; an error reply fails the
// statement.
static RdReply *rt_call(Rt *rt, size_t count, const char *const *words, const size_t *lengths) {
    rd_queue(rt->conn->redis, count, words, lengths);
    rt_flush(rt);
    RdReply *reply = rt_read(rt);
    if (reply->kind == '-') {
        char *message = text_format("Redis refused a command: %s", reply->text);
        rd_reply_free(reply);
        rt_fail(rt, message);
    }
    return reply;
}

static uint64_t rt_text_hash(const char *bytes, size_t length) {
    uint64_t hash = 1469598103934665603ULL;
    for (size_t index = 0; index < length; index++) {
        hash = (hash ^ (unsigned char)bytes[index]) * 1099511628211ULL;
    }
    return hash ^ (hash >> 29);
}

// Notes that `key` is watched: false when it was already.
static bool rt_watched_add(RtConn *conn, const char *key, size_t length) {
    if (conn->watched_count * 2 >= conn->watched_capacity) {
        size_t capacity = conn->watched_capacity == 0 ? 64 : conn->watched_capacity * 2;
        char **slots = calloc(capacity, sizeof(char *));
        if (slots == NULL) {
            out_of_memory();
        }
        for (size_t index = 0; index < conn->watched_capacity; index++) {
            char *kept = conn->watched[index];
            if (kept == NULL) {
                continue;
            }
            size_t slot = (size_t)rt_text_hash(kept, strlen(kept)) & (capacity - 1);
            while (slots[slot] != NULL) {
                slot = (slot + 1) & (capacity - 1);
            }
            slots[slot] = kept;
        }
        free(conn->watched);
        conn->watched = slots;
        conn->watched_capacity = capacity;
    }
    size_t mask = conn->watched_capacity - 1;
    size_t slot = (size_t)rt_text_hash(key, length) & mask;
    while (conn->watched[slot] != NULL) {
        if (strlen(conn->watched[slot]) == length &&
            memcmp(conn->watched[slot], key, length) == 0) {
            return false;
        }
        slot = (slot + 1) & mask;
    }
    char *kept = malloc(length + 1);
    if (kept == NULL) {
        out_of_memory();
    }
    memcpy(kept, key, length);
    kept[length] = '\0';
    conn->watched[slot] = kept;
    conn->watched_count++;
    return true;
}

// Redis forgot the keys watched (EXEC, UNWATCH, DISCARD).
static void rt_unwatched(RtConn *conn) {
    conn->watching = false;
    for (size_t index = 0; index < conn->watched_capacity && conn->watched_count > 0; index++) {
        if (conn->watched[index] != NULL) {
            free(conn->watched[index]);
            conn->watched[index] = NULL;
            conn->watched_count--;
        }
    }
}

// Queues WATCH of `key` when reads are watched (its reply is read by
// `rt_skip_watch`).
static bool rt_queue_watch(Rt *rt, const char *key, size_t length) {
    if (!rt->watch) {
        return false;
    }
    RtConn *conn = rt->conn;
    if (!rt_watched_add(conn, key, length)) {
        return false;
    }
    rd_queue(rt->conn->redis, 2, (const char *const[]){"WATCH", key},
             (const size_t[]){5, length});
    rt->conn->watching = true;
    return true;
}

static void rt_skip_watch(Rt *rt, bool queued) {
    if (queued) {
        RdReply *reply = rt_read(rt);
        rd_reply_free(reply);
    }
}

static char *rt_key(const char *table, int64_t key) {
    size_t name = strlen(table);
    char *out = malloc(name + 4 + 22);
    if (out == NULL) {
        out_of_memory();
    }
    out[0] = 't';
    out[1] = ':';
    memcpy(out + 2, table, name);
    out[2 + name] = ':';
    size_t length = 3 + name + rt_digits(out + 3 + name, key);
    out[length] = '\0';
    return out;
}

// `t:<table>:v:<column>:<value>`, the value's bytes as they are.
static void rt_value_key(Text *out, const char *table, const char *column, const String *value) {
    out->length = 0;
    text_add_c(out, "t:");
    text_add_c(out, table);
    text_add_c(out, ":v:");
    text_add_c(out, column);
    text_add_c(out, ":");
    if (rt_is_null(value)) {
        text_add_c(out, "n");
    } else {
        text_add(out, value->bytes, (size_t)value->length);
    }
}

// ----- Sets of ids -----------------------------------------------------------------------

typedef struct RtIds {
    int64_t *items;
    size_t count;
    size_t capacity;
} RtIds;

static void rt_ids_add(RtIds *ids, int64_t id) {
    if (ids->count == ids->capacity) {
        ids->capacity = ids->capacity == 0 ? 64 : ids->capacity * 2;
        ids->items = realloc(ids->items, ids->capacity * sizeof(int64_t));
        if (ids->items == NULL) {
            out_of_memory();
        }
    }
    ids->items[ids->count++] = id;
}

static int rt_id_order(const void *a, const void *b) {
    int64_t x = *(const int64_t *)a;
    int64_t y = *(const int64_t *)b;
    return x < y ? -1 : x > y ? 1 : 0;
}

// Sorted, each once.
static void rt_ids_settle(RtIds *ids) {
    if (ids->count == 0) {
        return;
    }
    qsort(ids->items, ids->count, sizeof(int64_t), rt_id_order);
    size_t kept = 1;
    for (size_t index = 1; index < ids->count; index++) {
        if (ids->items[index] != ids->items[kept - 1]) {
            ids->items[kept++] = ids->items[index];
        }
    }
    ids->count = kept;
}

// The ids of a reply listing them.
static void rt_ids_of(RtIds *ids, RdReply *reply) {
    for (size_t index = 0; reply->kind == '*' && index < reply->count; index++) {
        RdReply *item = reply->items[index];
        if (item->kind == '$' || item->kind == '+') {
            rt_ids_add(ids, strtoll(item->text, NULL, 10));
        } else if (item->kind == ':') {
            rt_ids_add(ids, item->number);
        }
    }
}

// The ids in `key`, a set (SMEMBERS) or sorted set (`words` read it).
static void rt_read_ids(Rt *rt, RtIds *ids, size_t count, const char *const *words,
                        const size_t *lengths, const char *key, size_t key_length) {
    bool queued = rt_queue_watch(rt, key, key_length);
    rd_queue(rt->conn->redis, count, words, lengths);
    rt_flush(rt);
    rt_skip_watch(rt, queued);
    RdReply *reply = rt_read(rt);
    if (reply->kind == '-') {
        char *message = text_format("Redis refused a command: %s", reply->text);
        rd_reply_free(reply);
        rt_fail(rt, message);
    }
    rt_ids_of(ids, reply);
    rd_reply_free(reply);
}

static void rt_set_ids(Rt *rt, RtIds *ids, const char *table, const char *column,
                       const String *value) {
    Text key = {0};
    rt_value_key(&key, table, column, value);
    rt_read_ids(rt, ids, 2, (const char *const[]){"SMEMBERS", key.bytes},
                (const size_t[]){8, key.length}, key.bytes, key.length);
    free(key.bytes);
}

static void rt_all_ids(Rt *rt, RtIds *ids, const char *table) {
    char *key = text_format("t:%s:ids", table);
    rt_read_ids(rt, ids, 4, (const char *const[]){"ZRANGE", key, "0", "-1"}, NULL, key,
                strlen(key));
    free(key);
}

// The ids whose score (in `key`, a sorted set) is in the range.
static void rt_range_ids(Rt *rt, RtIds *ids, const char *key, const char *low, const char *high) {
    rt_read_ids(rt, ids, 4, (const char *const[]){"ZRANGEBYSCORE", key, low, high}, NULL, key,
                strlen(key));
}

// ----- Reading rows ----------------------------------------------------------------------

static bool rt_table_has_id(MetaTable *table) {
    return table == NULL || table->has_id;
}

// A row from a hash's fields and values.
static RtRow *rt_row_of(Rt *rt, MetaTable *meta, int64_t key, RdReply *reply) {
    if (reply->kind != '*' || reply->count == 0) {
        return NULL;
    }
    size_t text = 3;
    for (size_t index = 0; index + 1 < reply->count; index += 2) {
        text += reply->items[index]->length + 1;
    }
    RtRow *row = rt_row_sized(rt->conn, key, reply->count / 2 + 1, text);
    char *names = row->texts;
    bool has_id = meta != NULL && meta->has_id;
    if (has_id) {
        memcpy(names, "id", 3);
        rt_row_add(row, names, rt_integer(key));
        names += 3;
    }
    for (size_t index = 0; index + 1 < reply->count; index += 2) {
        RdReply *field = reply->items[index];
        RdReply *value = reply->items[index + 1];
        if (field->text == NULL || strcmp(field->text, "#") == 0 || value->text == NULL ||
            value->length == 0) {
            continue;
        }
        String *cell = tagged(value->text[0], value->text + 1, value->length - 1);
        if (has_id && strcmp(field->text, "id") == 0) {
            rt_row_set(row, "id", cell);
            destrier_release(cell);
            continue;
        }
        // A hash has each field once.
        memcpy(names, field->text, field->length + 1);
        rt_row_add(row, names, cell);
        names += field->length + 1;
    }
    return row;
}

// The rows of `keys` in `table`, as the transaction sees them, in the
// keys' order; rows that do not exist are left out.
static size_t rt_fetch(Rt *rt, const char *table, RtIds *keys, RtRow ***out) {
    MetaTable *meta = meta_table(rt->meta, table);
    RtRow **rows = calloc(keys->count + 1, sizeof(RtRow *));
    // 1: read; 2: read and watched.
    char *asked = calloc(keys->count + 1, sizeof(char));
    if (rows == NULL || asked == NULL) {
        out_of_memory();
    }
    size_t asked_count = 0;
    for (size_t index = 0; index < keys->count; index++) {
        RtChange *change = rt_change_find(rt->conn, table, keys->items[index]);
        if (change != NULL) {
            rows[index] = change->current;
            continue;
        }
        char *key = rt_key(table, keys->items[index]);
        bool watched = rt_queue_watch(rt, key, strlen(key));
        rd_queue(rt->conn->redis, 2, (const char *const[]){"HGETALL", key}, NULL);
        free(key);
        asked[index] = watched ? 2 : 1;
        asked_count++;
    }
    if (asked_count > 0) {
        rt_flush(rt);
        for (size_t index = 0; index < keys->count; index++) {
            if (!asked[index]) {
                continue;
            }
            rt_skip_watch(rt, asked[index] == 2);
            RdReply *reply = rt_read(rt);
            rows[index] = rt_row_of(rt, meta, keys->items[index], reply);
            rd_reply_free(reply);
        }
    }
    free(asked);
    size_t kept = 0;
    for (size_t index = 0; index < keys->count; index++) {
        if (rows[index] != NULL) {
            rows[kept++] = rows[index];
        }
    }
    *out = rows;
    return kept;
}

// One row, as the transaction sees it; NULL when there is none.
static RtRow *rt_fetch_one(Rt *rt, const char *table, int64_t key) {
    RtIds keys = {0};
    rt_ids_add(&keys, key);
    RtRow **rows = NULL;
    size_t count = rt_fetch(rt, table, &keys, &rows);
    RtRow *row = count > 0 ? rows[0] : NULL;
    free(rows);
    free(keys.items);
    return row;
}

// The row as Redis has it, for a change: the transaction's original when
// it changed the row before.
static RtRow *rt_original(Rt *rt, const char *table, RtRow *row) {
    RtChange *change = rt_change_find(rt->conn, table, row->key);
    return change != NULL ? change->original : row;
}

// The rows of `table` holding `value` in `column`, as the transaction sees
// them.
static size_t rt_rows_holding(Rt *rt, const char *table, const char *column, String *value,
                              RtRow ***out) {
    RtIds ids = {0};
    if (strcmp(column, "id") == 0) {
        if (value->bytes[0] == 'i') {
            rt_ids_add(&ids, strtoll(value->bytes + 1, NULL, 10));
        }
    } else {
        rt_set_ids(rt, &ids, table, column, value);
    }
    // Rows the transaction changed to hold it (Redis's sets have the rows
    // as they were): those holding something else need not be fetched.
    for (size_t index = 0; index < rt->conn->change_count; index++) {
        RtChange *change = &rt->conn->changes[index];
        if (change->current == NULL || strcmp(change->table, table) != 0) {
            continue;
        }
        String *held = strcmp(column, "id") == 0 ? NULL : rt_row_get(change->current, column);
        bool same = strcmp(column, "id") == 0 ||
                    (rt_is_null(value) ? rt_is_null(held)
                                       : !rt_is_null(held) && rt_order(held, value) == 0);
        if (same) {
            rt_ids_add(&ids, change->key);
        }
    }
    rt_ids_settle(&ids);
    RtRow **rows = NULL;
    size_t count = rt_fetch(rt, table, &ids, &rows);
    free(ids.items);
    size_t kept = 0;
    for (size_t index = 0; index < count; index++) {
        String *held = rt_row_get(rows[index], column);
        bool same = rt_is_null(value) ? rt_is_null(held)
                                       : !rt_is_null(held) && rt_order(held, value) == 0;
        if (same) {
            rows[kept++] = rows[index];
        }
    }
    *out = rows;
    return kept;
}

// ----- Evaluating ----------------------------------------------------------------------

typedef struct RtSource {
    const char *alias;
    const char *table;
    MetaTable *meta;
    // A subquery's: its columns' names, and its rows.
    RtResult *result;
    Select *select;
} RtSource;

typedef struct RtScope {
    RtSource *sources;
    size_t count;
    RtRow **tuple;
    // An aggregate's rows: each a tuple.
    RtRow ***tuples;
    size_t tuple_count;
    bool aggregating;
    struct RtScope *outer;
} RtScope;

static String *rt_eval(Rt *rt, Node *node, RtScope *scope);
static RtResult *rt_select(Rt *rt, Select *select, RtScope *outer);

static bool rt_source_has(RtSource *source, const char *name) {
    if (source->result != NULL) {
        for (size_t index = 0; index < source->result->columns; index++) {
            if (strcmp(source->result->names[index], name) == 0) {
                return true;
            }
        }
        return false;
    }
    if (source->meta == NULL) {
        // A table the schema does not describe (`destrier_migration`).
        return true;
    }
    if (strcmp(name, "id") == 0) {
        return source->meta->has_id;
    }
    return meta_column(source->meta, name) != NULL;
}

static bool rt_source_named(RtSource *source, const char *name) {
    // A table given another name is known by that name only.
    return strcmp(source->alias, name) == 0;
}

// Where a column is: its scope and source.
static bool rt_locate(RtScope *scope, Node *column, RtScope **found_scope, size_t *found) {
    for (RtScope *level = scope; level != NULL; level = level->outer) {
        for (size_t index = 0; index < level->count; index++) {
            RtSource *source = &level->sources[index];
            bool match = column->table != NULL ? rt_source_named(source, column->table)
                                               : rt_source_has(source, column->name);
            if (match) {
                *found_scope = level;
                *found = index;
                return true;
            }
        }
    }
    return false;
}

static String *rt_column(Rt *rt, Node *node, RtScope *scope) {
    RtScope *level = NULL;
    size_t index = 0;
    if (!rt_locate(scope, node, &level, &index)) {
        rt_fail(rt, text_format("no such column: %s%s%s", node->table != NULL ? node->table : "",
                                node->table != NULL ? "." : "", node->name));
    }
    String *value = rt_row_get(level->tuple[index], node->name);
    if (value == NULL) {
        return rt_null();
    }
    destrier_retain(value);
    return value;
}

static RtResult *rt_subquery(Rt *rt, Select *select, RtScope *scope) {
    if (!correlated(select)) {
        for (size_t index = 0; index < rt->cached_count; index++) {
            if (rt->cached[index].select == select) {
                return rt->cached[index].result;
            }
        }
        RtResult *result = rt_select(rt, select, NULL);
        rt->cached = realloc(rt->cached, (rt->cached_count + 1) * sizeof(RtCached));
        if (rt->cached == NULL) {
            out_of_memory();
        }
        rt->cached[rt->cached_count++] = (RtCached){select, result};
        return result;
    }
    return rt_select(rt, select, scope);
}

static void rt_result_free(RtResult *result) {
    if (result == NULL) {
        return;
    }
    for (size_t index = 0; index < result->rows * result->columns; index++) {
        destrier_release(result->cells[index]);
    }
    free(result->cells);
    free(result);
}

// Frees a subquery's result unless it is kept.
static void rt_subquery_done(Rt *rt, Select *select, RtResult *result) {
    if (correlated(select)) {
        rt_result_free(result);
    }
    (void)rt;
}

static String *rt_compare(char operator, String *left, String *right) {
    if (rt_is_null(left) || rt_is_null(right)) {
        return rt_null();
    }
    int order = rt_order(left, right);
    bool holds = operator == '='   ? order == 0
                 : operator == '!' ? order != 0
                 : operator == '<' ? order < 0
                 : operator == 'l' ? order <= 0
                 : operator == '>' ? order > 0
                                   : order >= 0;
    return rt_bool(holds);
}

// `value IN (items)` with SQL's three values.
static int rt_membership(String *value, String **items, size_t count) {
    if (rt_is_null(value)) {
        return -1;
    }
    bool unknown = false;
    for (size_t index = 0; index < count; index++) {
        if (rt_is_null(items[index])) {
            unknown = true;
        } else if (rt_order(value, items[index]) == 0) {
            return 1;
        }
    }
    return unknown ? -1 : 0;
}

static String *rt_arithmetic(Rt *rt, char operator, String *left, String *right) {
    if (operator == '|') {
        if (rt_is_null(left) || rt_is_null(right)) {
            return rt_null();
        }
        Text text = {0};
        rt_text_of(&text, left);
        rt_text_of(&text, right);
        String *cell = tagged('t', text.bytes != NULL ? text.bytes : "", text.length);
        free(text.bytes);
        return cell;
    }
    if (rt_is_null(left) || rt_is_null(right)) {
        return rt_null();
    }
    if (!rt_numeric(left) || !rt_numeric(right)) {
        rt_fail(rt, copy_text("arithmetic on a value that is not a number"));
    }
    if (left->bytes[0] != 'r' && right->bytes[0] != 'r') {
        int64_t x = (int64_t)rt_number(left);
        int64_t y = (int64_t)rt_number(right);
        if (left->bytes[0] == 'i') {
            x = strtoll(left->bytes + 1, NULL, 10);
        }
        if (right->bytes[0] == 'i') {
            y = strtoll(right->bytes + 1, NULL, 10);
        }
        switch (operator) {
        case '+':
            return rt_integer(x + y);
        case '-':
            return rt_integer(x - y);
        case '*':
            return rt_integer(x * y);
        default:
            return y == 0 ? rt_null() : rt_integer(x / y);
        }
    }
    double x = rt_number(left);
    double y = rt_number(right);
    switch (operator) {
    case '+':
        return rt_real(x + y);
    case '-':
        return rt_real(x - y);
    case '*':
        return rt_real(x * y);
    default:
        return y == 0 ? rt_null() : rt_real(x / y);
    }
}

// The distance between two vectors, in `*distance`; false when it is
// null.
static bool rt_distance_number(Rt *rt, String *a, String *b, String *kind, double *distance) {
    if (rt_is_null(a) || rt_is_null(b)) {
        return false;
    }
    // Buffers each thread keeps, the vectors being read for every row.
    static _Thread_local double *x = NULL;
    static _Thread_local size_t room_x = 0;
    static _Thread_local double *y = NULL;
    static _Thread_local size_t room_y = 0;
    int64_t size_x = vector_numbers_in(a->bytes + 1, (size_t)a->length - 1, &x, &room_x);
    // The vector searched for is the same for every row: read again only
    // when its text changed.
    static _Thread_local char *text_y = NULL;
    static _Thread_local size_t length_y = 0;
    static _Thread_local int64_t size_y = -1;
    size_t length = (size_t)b->length - 1;
    if (text_y == NULL || length != length_y || memcmp(text_y, b->bytes + 1, length) != 0) {
        size_y = vector_numbers_in(b->bytes + 1, length, &y, &room_y);
        char *copy = realloc(text_y, length + 1);
        if (copy == NULL) {
            free(text_y);
            text_y = NULL;
        } else {
            memcpy(copy, b->bytes + 1, length);
            text_y = copy;
            length_y = length;
        }
    }
    if (size_x < 0 || size_y < 0 || size_x != size_y) {
        rt_fail(rt, size_x < 0 || size_y < 0
                        ? copy_text("a vector is written `[1,2.5,3]`")
                        : text_format("vectors of %" PRId64 " and %" PRId64 " dimensions", size_x,
                                      size_y));
    }
    const char *which = kind != NULL && !rt_is_null(kind) ? kind->bytes + 1 : "cosine";
    *distance = vector_distance(x, y, size_x, vector_kind(which), -1);
    return !isnan(*distance);
}

static String *rt_distance(Rt *rt, String *a, String *b, String *kind) {
    double distance;
    return rt_distance_number(rt, a, b, kind, &distance) ? rt_real(distance) : rt_null();
}

static String *rt_aggregate(Rt *rt, Node *node, RtScope *scope) {
    const char *name = node->name;
    bool star = node->count == 0 || node->items[0]->kind == N_STAR;
    RtRow **saved = scope->tuple;
    int64_t count = 0;
    String *best = NULL;
    double total = 0;
    bool real = false;
    int64_t integer_total = 0;
    for (size_t index = 0; index < scope->tuple_count; index++) {
        scope->tuple = scope->tuples[index];
        if (star) {
            count++;
            continue;
        }
        String *value = rt_eval(rt, node->items[0], scope);
        if (rt_is_null(value)) {
            destrier_release(value);
            continue;
        }
        count++;
        if (strcmp(name, "min") == 0 || strcmp(name, "max") == 0) {
            int order = best == NULL ? 0 : rt_order(value, best);
            if (best == NULL || (name[1] == 'i' ? order < 0 : order > 0)) {
                if (best != NULL) {
                    destrier_release(best);
                }
                best = value;
                continue;
            }
        } else if (strcmp(name, "sum") == 0 || strcmp(name, "avg") == 0) {
            if (value->bytes[0] == 'i' && !real) {
                integer_total += strtoll(value->bytes + 1, NULL, 10);
            } else {
                real = true;
            }
            total += rt_number(value);
        }
        destrier_release(value);
    }
    scope->tuple = saved;
    if (strcmp(name, "count") == 0) {
        return rt_integer(count);
    }
    if (strcmp(name, "min") == 0 || strcmp(name, "max") == 0) {
        return best != NULL ? best : rt_null();
    }
    if (count == 0) {
        return rt_null();
    }
    if (strcmp(name, "sum") == 0) {
        return real ? rt_real(total) : rt_integer(integer_total);
    }
    return rt_real(total / (double)count);
}

// Whether `node` is a value known before any row is read.
static bool rt_known_value(Node *node) {
    switch (node->kind) {
    case N_PARAMETER:
    case N_TEXT:
    case N_INTEGER:
    case N_REAL:
    case N_TRUE:
    case N_FALSE:
    case N_NULL:
        return true;
    case N_NEGATE:
        return rt_known_value(node->items[0]);
    default:
        return false;
    }
}

static int rt_in_order(const void *a, const void *b) {
    return rt_order(*(String *const *)a, *(String *const *)b);
}

// The sorted values of an `IN (...)` list of known values, worked out the
// first time the statement checks it; NULL for short lists (walked as
// they are) and lists that read a row's columns.
static RtInList *rt_in_list(Rt *rt, Node *node, RtScope *scope) {
    size_t count = node->count - 1;
    if (count < 8) {
        return NULL;
    }
    for (size_t index = 0; index < rt->in_list_count; index++) {
        if (rt->in_lists[index].node == node) {
            return &rt->in_lists[index];
        }
    }
    for (size_t index = 1; index < node->count; index++) {
        if (!rt_known_value(node->items[index])) {
            return NULL;
        }
    }
    String **sorted = calloc(count + 1, sizeof(String *));
    if (sorted == NULL) {
        out_of_memory();
    }
    size_t kept = 0;
    bool has_null = false;
    for (size_t index = 1; index < node->count; index++) {
        String *item = rt_eval(rt, node->items[index], scope);
        if (rt_is_null(item)) {
            has_null = true;
            destrier_release(item);
        } else {
            sorted[kept++] = item;
        }
    }
    qsort(sorted, kept, sizeof(String *), rt_in_order);
    rt->in_lists = realloc(rt->in_lists, (rt->in_list_count + 1) * sizeof(RtInList));
    if (rt->in_lists == NULL) {
        out_of_memory();
    }
    rt->in_lists[rt->in_list_count] = (RtInList){node, sorted, kept, has_null};
    return &rt->in_lists[rt->in_list_count++];
}

// `value IN (list)` with SQL's three values, by binary search.
static int rt_in_sorted(String *value, RtInList *list) {
    if (rt_is_null(value)) {
        return -1;
    }
    size_t low = 0;
    size_t high = list->count;
    while (low < high) {
        size_t middle = low + (high - low) / 2;
        int order = rt_order(list->sorted[middle], value);
        if (order == 0) {
            return 1;
        }
        if (order < 0) {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    return list->has_null ? -1 : 0;
}

static String *rt_eval(Rt *rt, Node *node, RtScope *scope) {
    switch (node->kind) {
    case N_PARAMETER: {
        String *value = statement_parameter(rt->parameters, node->integer);
        if (value == NULL) {
            rt_fail(rt, text_format("no value is given for $%" PRId64, node->integer));
        }
        // A decimal, of at most 15 digits, is kept as a number.
        if (value->length > 0 && value->bytes[0] == 'm') {
            return tagged_c('r', value->bytes + 1);
        }
        destrier_retain(value);
        return value;
    }
    case N_TEXT:
        return tagged_c('t', node->name);
    case N_INTEGER:
        return rt_integer(node->integer);
    case N_REAL:
        return rt_real(node->real);
    case N_TRUE:
        return rt_bool(true);
    case N_FALSE:
        return rt_bool(false);
    case N_NULL:
        return rt_null();
    case N_COLUMN:
        return rt_column(rt, node, scope);
    case N_EXCLUDED: {
        String *value = rt_row_get(rt->excluded, node->name);
        if (value == NULL) {
            return rt_null();
        }
        destrier_retain(value);
        return value;
    }
    case N_ARITHMETIC: {
        String *left = rt_eval(rt, node->items[0], scope);
        String *right = rt_eval(rt, node->items[1], scope);
        String *value = rt_arithmetic(rt, node->operator, left, right);
        destrier_release(left);
        destrier_release(right);
        return value;
    }
    case N_NEGATE: {
        String *inner = rt_eval(rt, node->items[0], scope);
        String *zero = rt_integer(0);
        String *value = rt_arithmetic(rt, '-', zero, inner);
        destrier_release(zero);
        destrier_release(inner);
        return value;
    }
    case N_NOT: {
        String *inner = rt_eval(rt, node->items[0], scope);
        int truth = rt_truth(inner);
        destrier_release(inner);
        return rt_truth_value(truth < 0 ? -1 : !truth);
    }
    case N_AND:
    case N_OR: {
        String *left = rt_eval(rt, node->items[0], scope);
        int a = rt_truth(left);
        destrier_release(left);
        if (node->kind == N_AND && a == 0) {
            return rt_bool(false);
        }
        if (node->kind == N_OR && a == 1) {
            return rt_bool(true);
        }
        String *right = rt_eval(rt, node->items[1], scope);
        int b = rt_truth(right);
        destrier_release(right);
        if (node->kind == N_AND) {
            return rt_truth_value(b == 0 ? 0 : (a < 0 || b < 0) ? -1 : 1);
        }
        return rt_truth_value(b == 1 ? 1 : (a < 0 || b < 0) ? -1 : 0);
    }
    case N_COMPARE: {
        String *left = rt_eval(rt, node->items[0], scope);
        String *right = rt_eval(rt, node->items[1], scope);
        String *value = rt_compare(node->operator, left, right);
        destrier_release(left);
        destrier_release(right);
        return value;
    }
    case N_IS_NULL: {
        String *inner = rt_eval(rt, node->items[0], scope);
        bool null = rt_is_null(inner);
        destrier_release(inner);
        return rt_bool(node->negated ? !null : null);
    }
    case N_LIKE: {
        String *value = rt_eval(rt, node->items[0], scope);
        String *pattern = rt_eval(rt, node->items[1], scope);
        String *result;
        if (rt_is_null(value) || rt_is_null(pattern)) {
            result = rt_null();
        } else {
            Text text = {0};
            rt_text_of(&text, value);
            const char *bytes = text.bytes != NULL ? text.bytes : "";
            result = rt_bool(rt_like(bytes, bytes + text.length, pattern->bytes + 1,
                                     pattern->bytes + pattern->length));
            free(text.bytes);
        }
        destrier_release(value);
        destrier_release(pattern);
        return result;
    }
    case N_IN_LIST: {
        String *value = rt_eval(rt, node->items[0], scope);
        RtInList *known = rt_in_list(rt, node, scope);
        if (known != NULL) {
            int truth = rt_in_sorted(value, known);
            destrier_release(value);
            return rt_truth_value(truth < 0 ? -1 : node->negated ? !truth : truth);
        }
        size_t count = node->count - 1;
        String **items = calloc(count + 1, sizeof(String *));
        if (items == NULL) {
            out_of_memory();
        }
        for (size_t index = 0; index < count; index++) {
            items[index] = rt_eval(rt, node->items[index + 1], scope);
        }
        int truth = rt_membership(value, items, count);
        for (size_t index = 0; index < count; index++) {
            destrier_release(items[index]);
        }
        free(items);
        destrier_release(value);
        return rt_truth_value(truth < 0 ? -1 : node->negated ? !truth : truth);
    }
    case N_IN_SELECT: {
        String *value = rt_eval(rt, node->items[0], scope);
        RtResult *result = rt_subquery(rt, node->select, scope);
        String **items = calloc(result->rows + 1, sizeof(String *));
        if (items == NULL) {
            out_of_memory();
        }
        for (size_t index = 0; index < result->rows; index++) {
            items[index] = result->cells[index * result->columns];
        }
        int truth = rt_membership(value, items, result->rows);
        free(items);
        rt_subquery_done(rt, node->select, result);
        destrier_release(value);
        return rt_truth_value(truth < 0 ? -1 : node->negated ? !truth : truth);
    }
    case N_EXISTS: {
        RtResult *result = rt_subquery(rt, node->select, scope);
        bool any = result->rows > 0;
        rt_subquery_done(rt, node->select, result);
        return rt_bool(node->negated ? !any : any);
    }
    case N_SELECT: {
        RtResult *result = rt_subquery(rt, node->select, scope);
        String *value = result->rows > 0 && result->columns > 0 ? result->cells[0] : NULL;
        if (value != NULL) {
            destrier_retain(value);
        } else {
            value = rt_null();
        }
        rt_subquery_done(rt, node->select, result);
        return value;
    }
    case N_CALL: {
        if (is_aggregate(node)) {
            if (scope == NULL || !scope->aggregating) {
                rt_fail(rt, text_format("%s() is used outside a select's columns", node->name));
            }
            return rt_aggregate(rt, node, scope);
        }
        if (strcmp(node->name, "coalesce") == 0) {
            for (size_t index = 0; index < node->count; index++) {
                String *value = rt_eval(rt, node->items[index], scope);
                if (!rt_is_null(value)) {
                    return value;
                }
                destrier_release(value);
            }
            return rt_null();
        }
        if (strcmp(node->name, "round") == 0 && node->count == 2) {
            String *value = rt_eval(rt, node->items[0], scope);
            String *places = rt_eval(rt, node->items[1], scope);
            if (!rt_is_null(value) && !rt_is_null(places)) {
                char digits[400];
                int count = (int)rt_number(places);
                snprintf(digits, sizeof digits, "%.*f", count < 0 ? 0 : count > 15 ? 15 : count,
                         rt_number(value));
                destrier_release(value);
                value = tagged_c('r', digits);
            }
            destrier_release(places);
            return value;
        }
        if ((strcmp(node->name, "lower") == 0 || strcmp(node->name, "upper") == 0) &&
            node->count == 1) {
            String *value = rt_eval(rt, node->items[0], scope);
            if (rt_is_null(value) || rt_numeric(value)) {
                return value;
            }
            String *changed = rt_case(value, node->name[0] == 'l');
            destrier_release(value);
            return changed;
        }
        if (strcmp(node->name, "length") == 0 && node->count == 1) {
            String *value = rt_eval(rt, node->items[0], scope);
            if (rt_is_null(value)) {
                return value;
            }
            int64_t letters = 0;
            for (int64_t index = 1; index < value->length; index++) {
                letters += (value->bytes[index] & 0xC0) != 0x80;
            }
            destrier_release(value);
            return rt_integer(letters);
        }
        if (strcmp(node->name, "destrier_nearest") == 0 && node->count == 1) {
            String *id = rt_eval(rt, node->items[0], scope);
            bool found = id->bytes[0] == 'i' && vector_nearest_has(strtoll(id->bytes + 1, NULL, 10));
            destrier_release(id);
            return rt_bool(found);
        }
        if (strcmp(node->name, "destrier_vector_distance") == 0 && node->count == 3) {
            String *a = rt_eval(rt, node->items[0], scope);
            String *b = rt_eval(rt, node->items[1], scope);
            String *kind = rt_eval(rt, node->items[2], scope);
            String *value = rt_distance(rt, a, b, kind);
            destrier_release(a);
            destrier_release(b);
            destrier_release(kind);
            return value;
        }
        rt_fail(rt, text_format("Redis cannot run the function %s", node->name));
    }
    case N_STAR:
    default:
        rt_fail(rt, copy_text("Redis cannot run this statement: an unexpected value"));
    }
}

static int rt_holds(Rt *rt, Node *condition, RtScope *scope) {
    if (condition == NULL) {
        return 1;
    }
    String *value = rt_eval(rt, condition, scope);
    int truth = rt_truth(value);
    destrier_release(value);
    return truth;
}

static bool rt_has_aggregate(Node *node) {
    if (node == NULL) {
        return false;
    }
    if (is_aggregate(node)) {
        return true;
    }
    for (size_t index = 0; index < node->count; index++) {
        if (rt_has_aggregate(node->items[index])) {
            return true;
        }
    }
    return false;
}

// ----- Narrowing the rows read -------------------------------------------------------------

typedef struct RtQuery {
    Select *select;
    RtScope scope;
    // The tuples kept, each `scope.count` rows.
    RtRow ***tuples;
    size_t tuple_count;
    size_t tuple_capacity;
    // Where the tuples are (see `rt_keep`).
    RtRow **block;
    RtRow **block_next;
    size_t block_left;
    // Enough tuples kept to stop (a limit with no order).
    size_t enough;
} RtQuery;

// Which of the query's sources a column of it is, or -1 when it is not
// one of them (an outer row's).
static int rt_source_of(RtQuery *query, Node *column) {
    for (size_t index = 0; index < query->scope.count; index++) {
        RtSource *source = &query->scope.sources[index];
        bool match = column->table != NULL ? rt_source_named(source, column->table)
                                           : rt_source_has(source, column->name);
        if (match) {
            return (int)index;
        }
    }
    return -1;
}

// Whether `node` can be worked out with the sources before `level` (and
// outer rows).
static bool rt_bound(RtQuery *query, Node *node, size_t level) {
    switch (node->kind) {
    case N_PARAMETER:
    case N_TEXT:
    case N_INTEGER:
    case N_REAL:
    case N_TRUE:
    case N_FALSE:
    case N_NULL:
        return true;
    case N_NEGATE:
        return rt_bound(query, node->items[0], level);
    case N_COLUMN: {
        int source = rt_source_of(query, node);
        return source < (int)level;
    }
    default:
        return false;
    }
}

// The column of source `level` that `node` is, if it is one.
static bool rt_is_column_of(RtQuery *query, Node *node, size_t level) {
    return node->kind == N_COLUMN && rt_source_of(query, node) == (int)level;
}

static void rt_ids_intersect(RtIds *into, RtIds *with, bool *first) {
    rt_ids_settle(with);
    if (*first) {
        free(into->items);
        *into = *with;
        *first = false;
        return;
    }
    size_t kept = 0;
    size_t other = 0;
    for (size_t index = 0; index < into->count; index++) {
        while (other < with->count && with->items[other] < into->items[index]) {
            other++;
        }
        if (other < with->count && with->items[other] == into->items[index]) {
            into->items[kept++] = into->items[index];
        }
    }
    into->count = kept;
    free(with->items);
}

static bool rt_indexed(MetaColumn *column) {
    return column != NULL && column->kind != 'v';
}

// The ids of the rows holding `value` (null holds none).
static void rt_equal_ids(Rt *rt, RtSource *source, MetaColumn *column, const char *name,
                         String *value, RtIds *ids) {
    if (rt_is_null(value)) {
        return;
    }
    if (strcmp(name, "id") == 0) {
        if (rt_numeric(value)) {
            double number = rt_number(value);
            if (number == (double)(int64_t)number) {
                rt_ids_add(ids, (int64_t)number);
            }
        }
        return;
    }
    String *kept = rt_as_kind(value, column->kind);
    rt_set_ids(rt, ids, source->table, name, kept);
    destrier_release(kept);
}

// What one condition (a part of an AND) says of the ids of source
// `level`: false when it says nothing.
static bool rt_narrow(Rt *rt, RtQuery *query, size_t level, Node *condition, RtIds *ids) {
    RtSource *source = &query->scope.sources[level];
    if (source->meta == NULL) {
        return false;
    }
    switch (condition->kind) {
    case N_COMPARE: {
        Node *column = condition->items[0];
        Node *value = condition->items[1];
        char operator = condition->operator;
        if (!rt_is_column_of(query, column, level)) {
            Node *swap = column;
            column = value;
            value = swap;
            operator = operator == '<'   ? '>'
                       : operator == 'l' ? 'g'
                       : operator == '>' ? '<'
                       : operator == 'g' ? 'l'
                                         : operator;
        }
        if (!rt_is_column_of(query, column, level) || !rt_bound(query, value, level) ||
            operator == '!') {
            return false;
        }
        bool is_id = strcmp(column->name, "id") == 0;
        MetaColumn *meta = is_id ? NULL : meta_column(source->meta, column->name);
        if (!is_id && !rt_indexed(meta)) {
            return false;
        }
        String *known = rt_eval(rt, value, &query->scope);
        if (operator == '=') {
            rt_equal_ids(rt, source, meta, column->name, known, ids);
            destrier_release(known);
            return true;
        }
        if ((!is_id && meta->kind != 'i' && meta->kind != 'r') ||
            (!rt_is_null(known) && !rt_numeric(known))) {
            destrier_release(known);
            return false;
        }
        if (rt_is_null(known)) {
            destrier_release(known);
            return true;
        }
        Text bound = {0};
        if (operator == '<' || operator == '>') {
            text_add_c(&bound, "(");
        }
        Text number = {0};
        real_text(&number, rt_number(known));
        text_add_c(&bound, number.bytes);
        free(number.bytes);
        destrier_release(known);
        char *key = is_id ? text_format("t:%s:ids", source->table)
                          : text_format("t:%s:n:%s", source->table, column->name);
        bool upward = operator == '>' || operator == 'g';
        rt_range_ids(rt, ids, key, upward ? bound.bytes : "-inf", upward ? "+inf" : bound.bytes);
        free(key);
        free(bound.bytes);
        return true;
    }
    case N_IN_LIST: {
        Node *column = condition->items[0];
        if (condition->negated || !rt_is_column_of(query, column, level)) {
            return false;
        }
        bool is_id = strcmp(column->name, "id") == 0;
        MetaColumn *meta = is_id ? NULL : meta_column(source->meta, column->name);
        if (!is_id && !rt_indexed(meta)) {
            return false;
        }
        for (size_t index = 1; index < condition->count; index++) {
            if (!rt_bound(query, condition->items[index], level)) {
                return false;
            }
        }
        for (size_t index = 1; index < condition->count; index++) {
            String *known = rt_eval(rt, condition->items[index], &query->scope);
            rt_equal_ids(rt, source, meta, column->name, known, ids);
            destrier_release(known);
        }
        return true;
    }
    case N_IN_SELECT: {
        Node *column = condition->items[0];
        if (condition->negated || !rt_is_column_of(query, column, level) ||
            correlated(condition->select)) {
            return false;
        }
        bool is_id = strcmp(column->name, "id") == 0;
        MetaColumn *meta = is_id ? NULL : meta_column(source->meta, column->name);
        if (!is_id && !rt_indexed(meta)) {
            return false;
        }
        RtResult *result = rt_subquery(rt, condition->select, NULL);
        for (size_t index = 0; index < result->rows; index++) {
            rt_equal_ids(rt, source, meta, column->name, result->cells[index * result->columns],
                         ids);
        }
        return true;
    }
    case N_CALL: {
        // The rows a vector index proposes (vectors.c).
        if (strcmp(condition->name, "destrier_nearest") != 0 || condition->count != 1 ||
            !rt_is_column_of(query, condition->items[0], level)) {
            return false;
        }
        for (size_t at = 0; at < vector_nearest_count; at++) {
            rt_ids_add(ids, vector_nearest[at]);
        }
        return true;
    }
    case N_IS_NULL: {
        Node *column = condition->items[0];
        if (condition->negated || !rt_is_column_of(query, column, level)) {
            return false;
        }
        MetaColumn *meta = meta_column(source->meta, column->name);
        if (!rt_indexed(meta)) {
            return false;
        }
        String *null = rt_null();
        rt_set_ids(rt, ids, source->table, column->name, null);
        destrier_release(null);
        return true;
    }
    default:
        return false;
    }
}

static void rt_conjuncts(Node *node, Node ***items, size_t *count) {
    if (node == NULL) {
        return;
    }
    if (node->kind == N_AND) {
        rt_conjuncts(node->items[0], items, count);
        rt_conjuncts(node->items[1], items, count);
        return;
    }
    *items = realloc(*items, (*count + 1) * sizeof(Node *));
    if (*items == NULL) {
        out_of_memory();
    }
    (*items)[(*count)++] = node;
}

// The ids of the rows of source `level` to read.
static void rt_candidates(Rt *rt, RtQuery *query, size_t level, RtIds *out) {
    RtSource *source = &query->scope.sources[level];
    Select *select = query->select;
    Node **conditions = NULL;
    size_t count = 0;
    if (level == 0) {
        rt_conjuncts(select->where, &conditions, &count);
    } else {
        Join *join = &select->joins[level - 1];
        rt_conjuncts(join->on, &conditions, &count);
        if (!join->keep) {
            rt_conjuncts(select->where, &conditions, &count);
        }
    }
    bool first = true;
    RtIds ids = {0};
    for (size_t index = 0; index < count; index++) {
        RtIds found = {0};
        if (rt_narrow(rt, query, level, conditions[index], &found)) {
            rt_ids_intersect(&ids, &found, &first);
        } else {
            free(found.items);
        }
    }
    free(conditions);
    if (first) {
        rt_all_ids(rt, &ids, source->table);
    }
    for (size_t index = 0; index < rt->conn->change_count; index++) {
        RtChange *change = &rt->conn->changes[index];
        if (change->current != NULL && strcmp(change->table, source->table) == 0) {
            rt_ids_add(&ids, change->key);
        }
    }
    rt_ids_settle(&ids);
    *out = ids;
}

// ----- Selects -----------------------------------------------------------------------------

static void rt_keep(RtQuery *query) {
    if (query->tuple_count == query->tuple_capacity) {
        query->tuple_capacity = query->tuple_capacity == 0 ? 64 : query->tuple_capacity * 2;
        query->tuples = realloc(query->tuples, query->tuple_capacity * sizeof(RtRow **));
        if (query->tuples == NULL) {
            out_of_memory();
        }
    }
    // Taken from blocks of many, the first pointer of which is to the block
    // before.
    size_t size = query->scope.count + 1;
    if (query->block_left < size) {
        size_t room = query->tuple_count < 8 ? 8 * size : 256 * size;
        RtRow **block = malloc((room + 1) * sizeof(RtRow *));
        if (block == NULL) {
            out_of_memory();
        }
        block[0] = (RtRow *)query->block;
        query->block = block;
        query->block_next = block + 1;
        query->block_left = room;
    }
    RtRow **tuple = query->block_next;
    query->block_next += size;
    query->block_left -= size;
    memcpy(tuple, query->scope.tuple, query->scope.count * sizeof(RtRow *));
    query->tuples[query->tuple_count++] = tuple;
}

static void rt_tuples_free(RtQuery *query) {
    while (query->block != NULL) {
        RtRow **before = (RtRow **)query->block[0];
        free(query->block);
        query->block = before;
    }
    free(query->tuples);
}

// A subquery source's rows, as rows named by its columns.
static size_t rt_result_rows(Rt *rt, RtResult *result, RtRow ***out) {
    RtRow **rows = calloc(result->rows + 1, sizeof(RtRow *));
    if (rows == NULL) {
        out_of_memory();
    }
    for (size_t row = 0; row < result->rows; row++) {
        rows[row] = rt_row_new(rt->conn, (int64_t)row);
        for (size_t column = 0; column < result->columns; column++) {
            rt_row_set(rows[row], result->names[column],
                       result->cells[row * result->columns + column]);
        }
    }
    *out = rows;
    return result->rows;
}

static void rt_join(Rt *rt, RtQuery *query, size_t level) {
    if (query->enough > 0 && query->tuple_count >= query->enough) {
        return;
    }
    Select *select = query->select;
    if (level == query->scope.count) {
        if (rt_holds(rt, select->where, &query->scope) == 1) {
            rt_keep(query);
        }
        return;
    }
    RtSource *source = &query->scope.sources[level];
    RtRow **rows = NULL;
    size_t count = 0;
    RtIds ids = {0};
    size_t next_id = 0;
    size_t last_chunk = 0;
    if (source->select != NULL) {
        RtResult *result = rt_select(rt, source->select, query->scope.outer);
        count = rt_result_rows(rt, result, &rows);
        rt_result_free(result);
    } else {
        rt_candidates(rt, query, level, &ids);
    }
    Join *join = level > 0 ? &select->joins[level - 1] : NULL;
    bool matched = false;
    bool done = false;
    for (;;) {
        if (source->select == NULL) {
            // The rows are read in chunks when the query needs only its
            // first few (a `limit` and no order: the ids come in order), so
            // that `filter(...).limit(500)` of a large table reads about
            // 500 rows rather than every candidate. The first chunk is
            // what is still wanted and a few more (the candidates usually
            // all hold, as an index gave them); when too few held, each
            // next chunk is at least twice the one before.
            if (next_id >= ids.count) {
                break;
            }
            size_t chunk = ids.count - next_id;
            if (query->enough > 0) {
                size_t missing = query->enough - query->tuple_count;
                size_t wanted = last_chunk == 0 ? missing + 16 : missing * 2 + 16;
                wanted = wanted > last_chunk * 2 ? wanted : last_chunk * 2;
                chunk = chunk < wanted ? chunk : wanted;
                last_chunk = chunk;
            }
            RtIds part = {ids.items + next_id, chunk, chunk};
            next_id += chunk;
            free(rows);
            rows = NULL;
            count = rt_fetch(rt, source->table, &part, &rows);
        }
        for (size_t index = 0; index < count; index++) {
            query->scope.tuple[level] = rows[index];
            if (join != NULL && rt_holds(rt, join->on, &query->scope) != 1) {
                continue;
            }
            matched = true;
            rt_join(rt, query, level + 1);
            if (query->enough > 0 && query->tuple_count >= query->enough) {
                done = true;
                break;
            }
        }
        if (done || source->select != NULL) {
            break;
        }
    }
    if (join != NULL && join->keep && !matched) {
        query->scope.tuple[level] = NULL;
        rt_join(rt, query, level + 1);
    }
    query->scope.tuple[level] = NULL;
    free(rows);
    free(ids.items);
}

typedef struct RtSorted {
    RtRow **tuple;
    String **keys;
    // The keys that are Floats, read once (a distance, ...): their text
    // is not read again at each comparison.
    double *numbers;
    size_t position;
} RtSorted;

static _Thread_local Select *rt_sorting;

static int rt_sorted_order(const void *a, const void *b) {
    const RtSorted *x = a;
    const RtSorted *y = b;
    for (size_t index = 0; index < rt_sorting->order_count; index++) {
        const String *p = x->keys[index];
        const String *q = y->keys[index];
        int order;
        if (!rt_is_null(p) && !rt_is_null(q) && p->bytes[0] == 'r' && q->bytes[0] == 'r') {
            double a_number = x->numbers[index];
            double b_number = y->numbers[index];
            order = a_number < b_number ? -1 : a_number > b_number ? 1 : 0;
        } else {
            order = rt_sort_order(p, q);
        }
        if (order != 0) {
            return rt_sorting->order[index].descending ? -order : order;
        }
    }
    return x->position < y->position ? -1 : x->position > y->position ? 1 : 0;
}

// Moves the entry at `at` of a heap (the last in order on top) down to
// where it belongs.
static void rt_heap_down(RtSorted *heap, size_t count, size_t at) {
    for (;;) {
        size_t child = at * 2 + 1;
        if (child >= count) {
            return;
        }
        if (child + 1 < count && rt_sorted_order(&heap[child + 1], &heap[child]) > 0) {
            child++;
        }
        if (rt_sorted_order(&heap[child], &heap[at]) <= 0) {
            return;
        }
        RtSorted moved = heap[at];
        heap[at] = heap[child];
        heap[child] = moved;
        at = child;
    }
}

// Sorts `rows` as far as the first `wanted`: for a few of many (the ten
// nearest of a table), those are kept in a heap and the rest is not sorted.
static void rt_sort_first(RtSorted *rows, size_t count, size_t wanted) {
    if (wanted > 0 && wanted < count / 4) {
        for (size_t at = wanted / 2; at-- > 0;) {
            rt_heap_down(rows, wanted, at);
        }
        for (size_t index = wanted; index < count; index++) {
            if (rt_sorted_order(&rows[index], &rows[0]) < 0) {
                RtSorted moved = rows[0];
                rows[0] = rows[index];
                rows[index] = moved;
                rt_heap_down(rows, wanted, 0);
            }
        }
        count = wanted;
    }
    qsort(rows, count, sizeof(RtSorted), rt_sorted_order);
}

// The value of an `ORDER BY` key: a column of the select's (by its name)
// when no source has that name.
static String *rt_order_key(Rt *rt, Select *select, Node *key, RtScope *scope,
                            double *number) {
    if (key->kind == N_CALL && key->count == 3 &&
        strcmp(key->name, "destrier_vector_distance") == 0) {
        // Ordered by its number alone (`RtSorted.numbers`), never written
        // as text.
        String *a = rt_eval(rt, key->items[0], scope);
        String *b = rt_eval(rt, key->items[1], scope);
        String *kind = rt_eval(rt, key->items[2], scope);
        bool found = rt_distance_number(rt, a, b, kind, number);
        destrier_release(a);
        destrier_release(b);
        destrier_release(kind);
        return found ? tagged_c('r', "") : rt_null();
    }
    if (key->kind == N_COLUMN && key->table == NULL) {
        RtScope *level = NULL;
        size_t found = 0;
        if (!rt_locate(scope, key, &level, &found)) {
            for (size_t index = 0; index < select->column_count; index++) {
                if (strcmp(select->names[index], key->name) == 0) {
                    return rt_eval(rt, select->columns[index], scope);
                }
            }
        }
    }
    return rt_eval(rt, key, scope);
}

typedef struct RtGrouped {
    String *key;
    RtRow **tuple;
    size_t position;
} RtGrouped;

static int rt_grouped_order(const void *a, const void *b) {
    const RtGrouped *x = a;
    const RtGrouped *y = b;
    int order = rt_sort_order(x->key, y->key);
    if (order != 0) {
        return order;
    }
    return x->position < y->position ? -1 : x->position > y->position ? 1 : 0;
}

// The rows of a `GROUP BY`: one per value of the group's, in its order, of
// the aggregates over the tuples with that value.
static void rt_groups(Rt *rt, RtQuery *query, RtResult *result) {
    Select *select = query->select;
    size_t count = query->tuple_count;
    RtGrouped *all = calloc(count + 1, sizeof(RtGrouped));
    RtRow ***tuples = calloc(count + 1, sizeof(RtRow **));
    if (all == NULL || tuples == NULL) {
        out_of_memory();
    }
    for (size_t index = 0; index < count; index++) {
        query->scope.tuple = query->tuples[index];
        all[index] = (RtGrouped){rt_eval(rt, select->group, &query->scope), query->tuples[index],
                                 index};
    }
    qsort(all, count, sizeof(RtGrouped), rt_grouped_order);
    size_t groups = 0;
    for (size_t index = 0; index < count; index++) {
        tuples[index] = all[index].tuple;
        groups += index == 0 || rt_sort_order(all[index - 1].key, all[index].key) != 0;
    }
    result->capacity = groups * select->column_count + 1;
    result->cells = calloc(result->capacity, sizeof(String *));
    if (result->cells == NULL) {
        out_of_memory();
    }
    bool backward = select->order_count > 0 && select->order[0].descending;
    query->scope.aggregating = true;
    size_t start = 0;
    while (start < count) {
        size_t end = start + 1;
        while (end < count && rt_sort_order(all[start].key, all[end].key) == 0) {
            end++;
        }
        query->scope.tuple = tuples[start];
        query->scope.tuples = tuples + start;
        query->scope.tuple_count = end - start;
        size_t row = backward ? groups - 1 - result->rows : result->rows;
        for (size_t column = 0; column < select->column_count; column++) {
            result->cells[row * select->column_count + column] =
                rt_eval(rt, select->columns[column], &query->scope);
        }
        result->rows++;
        start = end;
    }
    for (size_t index = 0; index < count; index++) {
        destrier_release(all[index].key);
    }
    free(all);
    free(tuples);
}

static RtResult *rt_select(Rt *rt, Select *select, RtScope *outer) {
    RtQuery query = {0};
    query.select = select;
    size_t count = select->has_from ? 1 + select->join_count : 0;
    RtSource *sources = calloc(count + 1, sizeof(RtSource));
    RtRow **tuple = calloc(count + 1, sizeof(RtRow *));
    if (sources == NULL || tuple == NULL) {
        out_of_memory();
    }
    for (size_t index = 0; index < count; index++) {
        Source *from = index == 0 ? &select->from : &select->joins[index - 1].source;
        RtSource *source = &sources[index];
        source->alias = from->alias;
        source->table = from->table;
        source->select = from->select;
        if (from->table != NULL) {
            source->meta = meta_table(rt->meta, from->table);
        } else if (from->select != NULL) {
            // Its columns' names (the rows are read when joined).
            RtResult *names = calloc(1, sizeof(RtResult));
            if (names == NULL) {
                out_of_memory();
            }
            names->columns = from->select->column_count;
            names->names = from->select->names;
            source->result = names;
        }
    }
    query.scope = (RtScope){sources, count, tuple, NULL, 0, false, outer};
    bool grouped = select->group != NULL;
    for (size_t index = 0; index < select->column_count; index++) {
        grouped = grouped || rt_has_aggregate(select->columns[index]);
    }
    if (!grouped && select->order_count == 0 && select->limit >= 0) {
        query.enough = (size_t)(select->limit + select->offset);
        if (query.enough == 0) {
            query.enough = 1;
        }
    }
    if (count == 0) {
        if (rt_holds(rt, select->where, &query.scope) == 1) {
            rt_keep(&query);
        }
    } else {
        rt_join(rt, &query, 0);
    }
    RtResult *result = calloc(1, sizeof(RtResult));
    if (result == NULL) {
        out_of_memory();
    }
    result->columns = select->column_count;
    result->names = select->names;
    if (grouped && select->group != NULL) {
        rt_groups(rt, &query, result);
    } else if (grouped) {
        // One row, of the aggregates over every tuple.
        RtRow **none = calloc(count + 1, sizeof(RtRow *));
        if (none == NULL) {
            out_of_memory();
        }
        query.scope.tuple = query.tuple_count > 0 ? query.tuples[0] : none;
        query.scope.tuples = query.tuples;
        query.scope.tuple_count = query.tuple_count;
        query.scope.aggregating = true;
        result->capacity = select->column_count + 1;
        result->cells = calloc(result->capacity, sizeof(String *));
        if (result->cells == NULL) {
            out_of_memory();
        }
        for (size_t column = 0; column < select->column_count; column++) {
            result->cells[column] = rt_eval(rt, select->columns[column], &query.scope);
        }
        result->rows = 1;
        free(none);
    } else {
        RtSorted *sorted = calloc(query.tuple_count + 1, sizeof(RtSorted));
        String **keys = calloc(query.tuple_count * select->order_count + 1, sizeof(String *));
        double *numbers = calloc(query.tuple_count * select->order_count + 1, sizeof(double));
        if (sorted == NULL || keys == NULL || numbers == NULL) {
            out_of_memory();
        }
        for (size_t index = 0; index < query.tuple_count; index++) {
            sorted[index].tuple = query.tuples[index];
            sorted[index].position = index;
            if (select->order_count > 0) {
                sorted[index].keys = keys + index * select->order_count;
                sorted[index].numbers = numbers + index * select->order_count;
                query.scope.tuple = query.tuples[index];
                for (size_t key = 0; key < select->order_count; key++) {
                    double number = NAN;
                    String *value = rt_order_key(rt, select, select->order[key].value,
                                                 &query.scope, &number);
                    sorted[index].keys[key] = value;
                    if (!rt_is_null(value) && value->bytes[0] == 'r') {
                        sorted[index].numbers[key] = isnan(number) ? rt_number(value) : number;
                    }
                }
            }
        }
        size_t start = select->offset > 0 ? (size_t)select->offset : 0;
        size_t end = query.tuple_count;
        if (select->limit >= 0 && start + (size_t)select->limit < end) {
            end = start + (size_t)select->limit;
        }
        if (select->order_count > 0) {
            Select *saved = rt_sorting;
            rt_sorting = select;
            rt_sort_first(sorted, query.tuple_count, end);
            rt_sorting = saved;
        }
        for (size_t index = start; index < end; index++) {
            query.scope.tuple = sorted[index].tuple;
            for (size_t column = 0; column < select->column_count; column++) {
                String *cell = rt_eval(rt, select->columns[column], &query.scope);
                size_t at = result->rows * result->columns + column;
                if (at >= result->capacity) {
                    result->capacity = result->capacity == 0 ? 64 : result->capacity * 2;
                    while (result->capacity <= at) {
                        result->capacity *= 2;
                    }
                    result->cells = realloc(result->cells, result->capacity * sizeof(String *));
                    if (result->cells == NULL) {
                        out_of_memory();
                    }
                }
                result->cells[at] = cell;
            }
            result->rows++;
        }
        for (size_t index = 0; index < query.tuple_count * select->order_count; index++) {
            destrier_release(keys[index]);
        }
        free(keys);
        free(numbers);
        free(sorted);
    }
    rt_tuples_free(&query);
    for (size_t index = 0; index < count; index++) {
        free(sources[index].result);
    }
    free(sources);
    free(tuple);
    return result;
}

// ----- Writing ---------------------------------------------------------------------------

// A default, written as JSON by the backend, as a value of `kind`.
static String *rt_default(const char *json, char kind) {
    String *cell = json_default(json);
    if (kind == 'v' && cell->bytes[0] == 't') {
        String *vector = tagged('v', cell->bytes + 1, (size_t)cell->length - 1);
        destrier_release(cell);
        return vector;
    }
    String *kept = rt_as_kind(cell, kind);
    destrier_release(cell);
    return kept;
}

static void rt_check_not_null(Rt *rt, MetaTable *meta, RtRow *row) {
    for (size_t index = 0; meta != NULL && index < meta->count; index++) {
        MetaColumn *column = &meta->columns[index];
        if (!column->optional && rt_is_null(rt_row_get(row, column->name))) {
            rt_fail(rt, text_format("NOT NULL constraint failed: %s.%s", meta->name,
                                    column->name));
        }
    }
}

static bool rt_same(const String *a, const String *b) {
    if (rt_is_null(a) || rt_is_null(b)) {
        return rt_is_null(a) && rt_is_null(b);
    }
    return a->length == b->length && memcmp(a->bytes, b->bytes, (size_t)a->length) == 0;
}

// Each reference of `row` (changed since `before`) is to a row that exists.
static void rt_check_references(Rt *rt, MetaTable *meta, RtRow *row, RtRow *before) {
    for (size_t index = 0; meta != NULL && index < meta->count; index++) {
        MetaColumn *column = &meta->columns[index];
        String *value = rt_row_get(row, column->name);
        if (column->reference == NULL || rt_is_null(value) ||
            (before != NULL && rt_same(value, rt_row_get(before, column->name)))) {
            continue;
        }
        bool exists = value->bytes[0] == 'i' &&
                      rt_fetch_one(rt, column->reference,
                                   strtoll(value->bytes + 1, NULL, 10)) != NULL;
        if (!exists) {
            rt_fail(rt, text_format("FOREIGN KEY constraint failed: %s.%s refers to a row of %s "
                                    "that does not exist",
                                    meta->name, column->name, column->reference));
        }
    }
}

// Whether a row other than `row` holds its values of the columns `names`
// (separated by commas). A null value clashes with none.
static bool rt_clashes(Rt *rt, MetaTable *meta, RtRow *row, const char *names) {
    char *copy = copy_text(names);
    char **parts = NULL;
    size_t count = split_in_place(copy, ',', &parts);
    bool clash = false;
    bool complete = count > 0;
    for (size_t index = 0; index < count; index++) {
        complete = complete && !rt_is_null(rt_row_get(row, parts[index]));
    }
    if (complete) {
        RtRow **rows = NULL;
        size_t found =
            rt_rows_holding(rt, meta->name, parts[0], rt_row_get(row, parts[0]), &rows);
        for (size_t each = 0; each < found && !clash; each++) {
            if (rows[each]->key == row->key) {
                continue;
            }
            bool same = true;
            for (size_t index = 1; index < count && same; index++) {
                same = rt_same(rt_row_get(rows[each], parts[index]),
                               rt_row_get(row, parts[index]));
            }
            clash = same;
        }
        free(rows);
    }
    free(parts);
    free(copy);
    return clash;
}

// The unique key of `row` that another row holds too, or NULL. Keys whose
// values did not change since `before` are not looked at.
static const char *rt_unique_clash(Rt *rt, MetaTable *meta, RtRow *row, RtRow *before) {
    for (size_t index = 0; meta != NULL && index < meta->count + meta->together_count;
         index++) {
        const char *names = NULL;
        if (index < meta->count) {
            if (!meta->columns[index].unique) {
                continue;
            }
            names = meta->columns[index].name;
        } else {
            names = meta->together[index - meta->count];
        }
        if (before != NULL) {
            char *copy = copy_text(names);
            char **parts = NULL;
            size_t count = split_in_place(copy, ',', &parts);
            bool unchanged = true;
            for (size_t each = 0; each < count; each++) {
                unchanged = unchanged && rt_same(rt_row_get(row, parts[each]),
                                                 rt_row_get(before, parts[each]));
            }
            free(parts);
            free(copy);
            if (unchanged) {
                continue;
            }
        }
        if (rt_clashes(rt, meta, row, names)) {
            return names;
        }
    }
    return NULL;
}

static _Noreturn void rt_unique_fail(Rt *rt, MetaTable *meta, const char *names) {
    Text message = {0};
    text_add_c(&message, "UNIQUE constraint failed: ");
    char *copy = copy_text(names);
    char **parts = NULL;
    size_t count = split_in_place(copy, ',', &parts);
    for (size_t index = 0; index < count; index++) {
        text_add_c(&message, index > 0 ? ", " : "");
        text_add_c(&message, meta->name);
        text_add_c(&message, ".");
        text_add_c(&message, parts[index]);
    }
    free(parts);
    free(copy);
    rt_fail(rt, message.bytes);
}

static RtScope rt_row_scope(RtSource *source, const char *table, MetaTable *meta, RtRow **tuple) {
    *source = (RtSource){table, table, meta, NULL, NULL};
    return (RtScope){source, 1, tuple, NULL, 0, false, NULL};
}

static void rt_returning(Rt *rt, Parsed *parsed, MetaTable *meta, RtRow *row, Cells *cells) {
    RtSource source;
    RtRow *tuple[1] = {row};
    RtScope scope = rt_row_scope(&source, parsed->table, meta, tuple);
    for (size_t index = 0; index < parsed->returning_count; index++) {
        cells_add(cells, rt_eval(rt, parsed->returning[index], &scope));
    }
}

// Sets the assignments on `row`, checked.
static void rt_update_row(Rt *rt, const char *table, MetaTable *meta, RtRow *row,
                          Assignment *set, size_t count) {
    RtSource source;
    RtRow *tuple[1] = {row};
    RtScope scope = rt_row_scope(&source, table, meta, tuple);
    RtRow *changed = rt_row_copy(rt->conn, row);
    for (size_t index = 0; index < count; index++) {
        if (strcmp(set[index].column, "id") == 0) {
            continue;
        }
        MetaColumn *column = meta_column(meta, set[index].column);
        String *value = rt_eval(rt, set[index].value, &scope);
        String *kept = column != NULL ? rt_as_kind(value, column->kind) : value;
        if (column != NULL) {
            destrier_release(value);
        }
        rt_row_set(changed, set[index].column, kept);
        destrier_release(kept);
    }
    rt_check_not_null(rt, meta, changed);
    rt_check_references(rt, meta, changed, row);
    const char *clash = rt_unique_clash(rt, meta, changed, row);
    if (clash != NULL) {
        rt_unique_fail(rt, meta, clash);
    }
    RtChange *before = rt_change_find(rt->conn, table, row->key);
    rt_change_put(rt->conn, table, row->key, before != NULL ? before->original : row, changed);
}

// The next id of `table`: counted at once, outside the transaction, as
// SQL databases count theirs. A row given an id by hand may hold it: such
// an insert also counts `t:<table>:handmade` when it is made, which the
// transaction watches (once), so that one made between the check here and
// EXEC makes the transaction run again. The new row's own key is not
// watched: Redis looks through every key a client watches at each WATCH,
// which made a block inserting many rows quadratic.
//
// All of it is asked at once: whether the id is taken is seen from the
// highest id of the table, and only below that is its row looked for.
static int64_t rt_next_id(Rt *rt, const char *table) {
    char *key = text_format("t:%s:next", table);
    char *ids = text_format("t:%s:ids", table);
    char *handmade = text_format("t:%s:handmade", table);
    for (;;) {
        bool queued = rt_queue_watch(rt, handmade, strlen(handmade));
        rd_queue(rt->conn->redis, 2, (const char *const[]){"INCR", key}, NULL);
        rd_queue(rt->conn->redis, 4, (const char *const[]){"ZREVRANGE", ids, "0", "0"}, NULL);
        rt_flush(rt);
        rt_skip_watch(rt, queued);
        RdReply *counted = rt_read(rt);
        RdReply *highest = rt_read(rt);
        if (counted->kind == '-' || highest->kind == '-') {
            char *message = text_format("Redis refused a command: %s",
                                        counted->kind == '-' ? counted->text : highest->text);
            rd_reply_free(counted);
            rd_reply_free(highest);
            rt_fail(rt, message);
        }
        int64_t id = counted->number;
        RtIds last = {0};
        rt_ids_of(&last, highest);
        // A sorted set orders by doubles, which tell ids apart up to 2^53.
        bool above = (last.count == 0 || last.items[0] < id) && id < ((int64_t)1 << 53);
        free(last.items);
        rd_reply_free(counted);
        rd_reply_free(highest);
        if (rt_change_find(rt->conn, table, id) != NULL) {
            continue;
        }
        bool taken = false;
        if (!above) {
            char *row = rt_key(table, id);
            RdReply *exists = rt_call(rt, 2, (const char *const[]){"EXISTS", row}, NULL);
            free(row);
            taken = exists->kind == ':' && exists->number > 0;
            rd_reply_free(exists);
        }
        if (!taken) {
            free(handmade);
            free(ids);
            free(key);
            return id;
        }
    }
}

// The rows of `table` where `condition` holds, in the order of their ids.
static size_t rt_matching(Rt *rt, const char *table, Node *condition, RtRow ***out) {
    Select select = {0};
    select.has_from = true;
    select.from.table = (char *)table;
    select.from.alias = (char *)table;
    select.where = condition;
    select.limit = -1;
    RtSource source = {table, table, meta_table(rt->meta, table), NULL, NULL};
    RtRow *tuple[1] = {NULL};
    RtQuery query = {0};
    query.select = &select;
    query.scope = (RtScope){&source, 1, tuple, NULL, 0, false, NULL};
    rt_join(rt, &query, 0);
    RtRow **rows = calloc(query.tuple_count + 1, sizeof(RtRow *));
    if (rows == NULL) {
        out_of_memory();
    }
    for (size_t index = 0; index < query.tuple_count; index++) {
        rows[index] = query.tuples[index][0];
    }
    rt_tuples_free(&query);
    *out = rows;
    return query.tuple_count;
}

static int64_t rt_insert_one(Rt *rt, Parsed *parsed, MetaTable *meta, String **values,
                             Cells *cells) {
    const char *table = parsed->table;
    RtRow *row = rt_row_new(rt->conn, 0);
    bool id_given = false;
    for (size_t index = 0; index < parsed->column_count; index++) {
        const char *name = parsed->columns[index];
        if (strcmp(name, "id") == 0) {
            if (!rt_is_null(values[index])) {
                id_given = true;
                row->key = (int64_t)rt_number(values[index]);
            }
            continue;
        }
        MetaColumn *column = meta_column(meta, name);
        String *kept = column != NULL ? rt_as_kind(values[index], column->kind) : values[index];
        if (column == NULL) {
            destrier_retain(kept);
        }
        rt_row_set(row, name, kept);
        destrier_release(kept);
    }
    for (size_t index = 0; meta != NULL && index < meta->count; index++) {
        MetaColumn *column = &meta->columns[index];
        if (rt_row_get(row, column->name) == NULL && column->fallback != NULL) {
            String *fallback = rt_default(column->fallback, column->kind);
            rt_row_set(row, column->name, fallback);
            destrier_release(fallback);
        }
    }
    if (meta != NULL && meta->has_id && id_given) {
        String *id = rt_integer(row->key);
        rt_row_set(row, "id", id);
        destrier_release(id);
    }
    if (parsed->conflict == 'i') {
        if ((id_given && rt_fetch_one(rt, table, row->key) != NULL) ||
            rt_unique_clash(rt, meta, row, NULL) != NULL) {
            return 0;
        }
    }
    if (parsed->conflict == 'u') {
        // The rows holding the insert's values of the key: updated instead.
        RtRow **found = NULL;
        size_t count = 0;
        if (parsed->key_count > 0) {
            String *first = strcmp(parsed->keys[0], "id") == 0 && id_given
                                ? rt_row_get(row, "id")
                                : rt_row_get(row, parsed->keys[0]);
            if (!rt_is_null(first)) {
                count = rt_rows_holding(rt, table, parsed->keys[0], first, &found);
            }
        }
        size_t kept = 0;
        for (size_t each = 0; each < count; each++) {
            bool same = true;
            for (size_t index = 1; index < parsed->key_count && same; index++) {
                String *mine = rt_row_get(row, parsed->keys[index]);
                same = !rt_is_null(mine) &&
                       rt_same(rt_row_get(found[each], parsed->keys[index]), mine);
            }
            if (same) {
                found[kept++] = found[each];
            }
        }
        if (kept > 0) {
            rt->excluded = row;
            for (size_t each = 0; each < kept; each++) {
                rt_update_row(rt, table, meta, found[each], parsed->set, parsed->set_count);
                if (parsed->returning_count > 0) {
                    RtChange *change = rt_change_find(rt->conn, table, found[each]->key);
                    rt_returning(rt, parsed, meta, change->current, cells);
                }
            }
            rt->excluded = NULL;
            free(found);
            return 1;
        }
        free(found);
    }
    rt_check_not_null(rt, meta, row);
    rt_check_references(rt, meta, row, NULL);
    if (id_given) {
        if (rt_fetch_one(rt, table, row->key) != NULL) {
            rt_fail(rt, text_format("UNIQUE constraint failed: %s.id", table));
        }
    } else {
        row->key = rt_next_id(rt, table);
        if (meta != NULL && meta->has_id) {
            String *id = rt_integer(row->key);
            rt_row_set(row, "id", id);
            destrier_release(id);
        }
    }
    const char *clash = rt_unique_clash(rt, meta, row, NULL);
    if (clash != NULL) {
        rt_unique_fail(rt, meta, clash);
    }
    RtChange *before = rt_change_find(rt->conn, table, row->key);
    rt_change_put(rt->conn, table, row->key, before != NULL ? before->original : NULL, row);
    if (id_given) {
        rt_change_find(rt->conn, table, row->key)->handmade = true;
    }
    if (parsed->returning_count > 0) {
        rt_returning(rt, parsed, meta, row, cells);
    }
    return 1;
}

static int64_t rt_insert(Rt *rt, Parsed *parsed, Cells *cells, int64_t *columns) {
    MetaTable *meta = meta_table(rt->meta, parsed->table);
    *columns = (int64_t)parsed->returning_count;
    size_t count = parsed->column_count;
    String **values = calloc(count + 1, sizeof(String *));
    if (values == NULL) {
        out_of_memory();
    }
    int64_t changed = 0;
    if (parsed->select == NULL) {
        rt->inserting = values;
        for (size_t index = 0; index < count; index++) {
            values[index] = rt_eval(rt, parsed->values[index], NULL);
            rt->inserting_count = index + 1;
        }
        changed = rt_insert_one(rt, parsed, meta, values, cells);
        rt->inserting_count = 0;
        rt->inserting = NULL;
        for (size_t index = 0; index < count; index++) {
            destrier_release(values[index]);
        }
    } else {
        RtResult *result = rt_select(rt, parsed->select, NULL);
        for (size_t row = 0; row < result->rows; row++) {
            for (size_t index = 0; index < count; index++) {
                values[index] = index < result->columns
                                    ? result->cells[row * result->columns + index]
                                    : NULL;
                if (values[index] == NULL) {
                    values[index] = rt_null();
                } else {
                    destrier_retain(values[index]);
                }
            }
            rt->inserting = values;
            rt->inserting_count = count;
            changed += rt_insert_one(rt, parsed, meta, values, cells);
            rt->inserting_count = 0;
            rt->inserting = NULL;
            for (size_t index = 0; index < count; index++) {
                destrier_release(values[index]);
            }
        }
        rt_result_free(result);
    }
    free(values);
    return changed;
}

static int64_t rt_update(Rt *rt, Parsed *parsed, Cells *cells, int64_t *columns) {
    MetaTable *meta = meta_table(rt->meta, parsed->table);
    *columns = (int64_t)parsed->returning_count;
    RtRow **rows = NULL;
    size_t count = rt_matching(rt, parsed->table, parsed->where, &rows);
    for (size_t index = 0; index < count; index++) {
        rt_update_row(rt, parsed->table, meta, rows[index], parsed->set, parsed->set_count);
    }
    for (size_t index = 0; index < count && parsed->returning_count > 0; index++) {
        RtChange *change = rt_change_find(rt->conn, parsed->table, rows[index]->key);
        rt_returning(rt, parsed, meta, change->current, cells);
    }
    free(rows);
    return (int64_t)count;
}

// Deletes `rows` of `table`, doing first what the references to them say:
// deleting the rows referring to them (cascade), clearing the reference
// (clear), or failing (restrict).
static void rt_delete_rows(Rt *rt, const char *table, RtRow **rows, size_t count, int depth) {
    if (depth > 32) {
        rt_fail(rt, copy_text("references cascade too deeply"));
    }
    SchemaMeta *meta = rt->meta;
    for (size_t index = 0; meta != NULL && index < meta->count; index++) {
        MetaTable *other = &meta->tables[index];
        for (size_t each = 0; each < other->count; each++) {
            MetaColumn *column = &other->columns[each];
            if (column->reference == NULL || strcmp(column->reference, table) != 0) {
                continue;
            }
            for (size_t row = 0; row < count; row++) {
                String *id = rt_integer(rows[row]->key);
                RtRow **referring = NULL;
                size_t found = rt_rows_holding(rt, other->name, column->name, id, &referring);
                destrier_release(id);
                if (found > 0 && column->on_delete == 'r') {
                    free(referring);
                    rt_fail(rt, text_format("FOREIGN KEY constraint failed: rows of %s refer to "
                                            "the row of %s being deleted",
                                            other->name, table));
                }
                if (column->on_delete == 'n') {
                    for (size_t each_row = 0; each_row < found; each_row++) {
                        RtRow *cleared = rt_row_copy(rt->conn, referring[each_row]);
                        String *null = rt_null();
                        rt_row_set(cleared, column->name, null);
                        destrier_release(null);
                        RtChange *before =
                            rt_change_find(rt->conn, other->name, cleared->key);
                        rt_change_put(rt->conn, other->name, cleared->key,
                                      before != NULL ? before->original : referring[each_row],
                                      cleared);
                    }
                } else if (found > 0) {
                    rt_delete_rows(rt, other->name, referring, found, depth + 1);
                }
                free(referring);
            }
        }
    }
    for (size_t row = 0; row < count; row++) {
        RtChange *before = rt_change_find(rt->conn, table, rows[row]->key);
        rt_change_put(rt->conn, table, rows[row]->key,
                      before != NULL ? before->original : rows[row], NULL);
    }
}

static int64_t rt_delete(Rt *rt, Parsed *parsed) {
    RtRow **rows = NULL;
    size_t count = rt_matching(rt, parsed->table, parsed->where, &rows);
    if (count > 0) {
        rt_delete_rows(rt, parsed->table, rows, count, 0);
    }
    free(rows);
    return (int64_t)count;
}

// ----- Committing ------------------------------------------------------------------------

typedef struct RtWords {
    const char *words[8];
    size_t lengths[8];
    size_t count;
} RtWords;

static void rt_send(Rt *rt, size_t *queued, size_t count, const char *const *words,
                    const size_t *lengths) {
    rd_queue(rt->conn->redis, count, words, lengths);
    (*queued)++;
}

static bool rt_number_kind(char kind) {
    return kind == 'i' || kind == 'r';
}

// The commands keeping `column`'s indexes of the row `key`, from `before`
// to `after` (either NULL: no row).
static void rt_queue_index(Rt *rt, const char *table, MetaColumn *column, int64_t key,
                           String *before, String *after, bool existed, bool exists,
                           size_t *queued) {
    if (!rt_indexed(column)) {
        return;
    }
    if (existed && exists && rt_same(before, after)) {
        return;
    }
    char id[32];
    snprintf(id, sizeof id, "%" PRId64, key);
    Text set = {0};
    if (existed) {
        rt_value_key(&set, table, column->name, before);
        rt_send(rt, queued, 3, (const char *const[]){"SREM", set.bytes, id},
                (const size_t[]){4, set.length, strlen(id)});
    }
    if (exists) {
        rt_value_key(&set, table, column->name, after);
        rt_send(rt, queued, 3, (const char *const[]){"SADD", set.bytes, id},
                (const size_t[]){4, set.length, strlen(id)});
    }
    free(set.bytes);
    if (rt_number_kind(column->kind)) {
        char *sorted = text_format("t:%s:n:%s", table, column->name);
        if (existed && !rt_is_null(before) && (!exists || rt_is_null(after))) {
            rt_send(rt, queued, 3, (const char *const[]){"ZREM", sorted, id}, NULL);
        }
        if (exists && !rt_is_null(after)) {
            Text score = {0};
            real_text(&score, rt_number(after));
            rt_send(rt, queued, 4, (const char *const[]){"ZADD", sorted, score.bytes, id}, NULL);
            free(score.bytes);
        }
        free(sorted);
    }
}

// The commands making one change.
static void rt_queue_vector_change(Rt *rt, const char *table, int64_t key, size_t *queued);

static void rt_queue_change(Rt *rt, RtChange *change, size_t *queued) {
    MetaTable *meta = meta_table(rt->meta, change->table);
    RtRow *before = change->original;
    RtRow *after = change->current;
    if (before == NULL && after == NULL) {
        return;
    }
    rt_queue_vector_change(rt, change->table, change->key, queued);
    char *key = rt_key(change->table, change->key);
    char *ids = text_format("t:%s:ids", change->table);
    char id[32];
    snprintf(id, sizeof id, "%" PRId64, change->key);
    if (after == NULL) {
        rt_send(rt, queued, 2, (const char *const[]){"DEL", key}, NULL);
        rt_send(rt, queued, 3, (const char *const[]){"ZREM", ids, id}, NULL);
    } else {
        // The fields set (not null, changed) and those now null.
        size_t room = after->count + (before != NULL ? before->count : 0) + 4;
        const char **words = calloc(room * 2, sizeof(char *));
        size_t *lengths = calloc(room * 2, sizeof(size_t));
        const char **gone = calloc(room, sizeof(char *));
        if (words == NULL || lengths == NULL || gone == NULL) {
            out_of_memory();
        }
        size_t count = 0;
        words[count] = "HSET";
        lengths[count++] = 4;
        words[count] = key;
        lengths[count++] = strlen(key);
        if (before == NULL) {
            words[count] = "#";
            lengths[count++] = 1;
            words[count] = "";
            lengths[count++] = 0;
        }
        for (size_t index = 0; index < after->count; index++) {
            const char *name = after->names[index];
            String *value = after->values[index];
            if (strcmp(name, "id") == 0 || rt_is_null(value) ||
                rt_same(value, rt_row_get(before, name))) {
                continue;
            }
            words[count] = name;
            lengths[count++] = strlen(name);
            words[count] = value->bytes;
            lengths[count++] = (size_t)value->length;
        }
        if (count > 2) {
            rt_send(rt, queued, count, words, lengths);
        }
        size_t gone_count = 0;
        gone[gone_count++] = "HDEL";
        gone[gone_count++] = key;
        for (size_t index = 0; before != NULL && index < before->count; index++) {
            const char *name = before->names[index];
            if (strcmp(name, "id") != 0 && !rt_is_null(before->values[index]) &&
                rt_is_null(rt_row_get(after, name))) {
                gone[gone_count++] = name;
            }
        }
        if (gone_count > 2) {
            rt_send(rt, queued, gone_count, gone, NULL);
        }
        free(words);
        free(lengths);
        free(gone);
        if (before == NULL) {
            rt_send(rt, queued, 4, (const char *const[]){"ZADD", ids, id, id}, NULL);
            if (change->handmade) {
                char *handmade = text_format("t:%s:handmade", change->table);
                rt_send(rt, queued, 2, (const char *const[]){"INCR", handmade}, NULL);
                free(handmade);
            }
        }
    }
    for (size_t index = 0; meta != NULL && index < meta->count; index++) {
        MetaColumn *column = &meta->columns[index];
        rt_queue_index(rt, change->table, column, change->key, rt_row_get(before, column->name),
                       rt_row_get(after, column->name), before != NULL, after != NULL, queued);
    }
    free(ids);
    free(key);
}

// Queues, after a transaction's last command, that it no longer runs (see
// `rt_enter`): true when there is a reply to read.
static bool rt_queue_leave(RtConn *conn) {
    if (!conn->entered) {
        return false;
    }
    conn->entered = false;
    char *running = text_format("destrier:running:%s", conn->owner->name);
    rd_queue(conn->redis, 3, (const char *const[]){"ZREM", running, conn->id}, NULL);
    free(running);
    return true;
}

// Sends the held changes in MULTI/EXEC: false when another client changed
// what was read (watched) first.
static bool rt_commit(Rt *rt) {
    RtConn *conn = rt->conn;
    bool any = false;
    for (size_t index = 0; index < conn->change_count && !any; index++) {
        any = conn->changes[index].original != conn->changes[index].current;
    }
    if (!any) {
        if (conn->watching) {
            rd_queue(conn->redis, 1, (const char *const[]){"UNWATCH"}, NULL);
            bool leaving = rt_queue_leave(conn);
            rt_flush(rt);
            RdReply *reply = rt_read(rt);
            rd_reply_free(reply);
            rt_unwatched(conn);
            if (leaving) {
                reply = rt_read(rt);
                rd_reply_free(reply);
            }
        }
        return true;
    }
    rd_queue(conn->redis, 1, (const char *const[]){"MULTI"}, NULL);
    size_t queued = 0;
    for (size_t index = 0; index < conn->change_count; index++) {
        rt_queue_change(rt, &conn->changes[index], &queued);
    }
    rd_queue(conn->redis, 1, (const char *const[]){"EXEC"}, NULL);
    bool leaving = rt_queue_leave(conn);
    rt_flush(rt);
    char *problem = NULL;
    RdReply *exec = NULL;
    for (size_t index = 0; index < queued + 2; index++) {
        RdReply *reply = rd_read(conn->redis);
        if (reply == NULL) {
            conn->broken = true;
            free(problem);
            rt_fail(rt, copy_text("the connection to Redis broke while a transaction's writes "
                                  "were sent; they may not have been made"));
        }
        if (reply->kind == '-' && problem == NULL) {
            problem = copy_text(reply->text);
        }
        if (index == queued + 1) {
            exec = reply;
        } else {
            rd_reply_free(reply);
        }
    }
    rt_unwatched(conn);
    bool conflict = exec->kind == '_';
    rd_reply_free(exec);
    if (leaving) {
        // What EXEC said stands, whatever becomes of this one: the entry
        // stops counting by itself.
        RdReply *left = rd_read(conn->redis);
        conn->broken = conn->broken || left == NULL;
        rd_reply_free(left);
    }
    if (!conflict && problem != NULL) {
        rt_fail(rt, text_format("Redis refused a transaction's writes: %s", problem));
    }
    free(problem);
    return !conflict;
}

// ----- The lock of an atomic block running again -------------------------------------------
//
// As on Postgres, an atomic block whose transaction conflicted
// runs again alone: it takes `destrier:lock:<database>` (for a minute at
// most, so that a program that dies holding it does not hold it for ever)
// and waits for the transactions listed in `destrier:running:<database>`
// (a sorted set of connections, scored by when they stop counting) to
// end; a transaction begins once no block runs alone.

#define RT_LOCK_MILLISECONDS 60000

static RdReply *rt_lock_call(RtConn *conn, size_t count, const char *const *words, char **failure) {
    RdReply *reply = rd_call(conn->redis, count, words, NULL);
    if (reply == NULL) {
        conn->broken = true;
        *failure = copy_text("the connection to Redis broke");
        return NULL;
    }
    if (reply->kind == '-') {
        *failure = text_format("Redis refused a command: %s", reply->text);
        rd_reply_free(reply);
        return NULL;
    }
    return reply;
}

// Takes `conn` off the list of those running.
static char *rt_not_running(RtConn *conn) {
    char *key = text_format("destrier:running:%s", conn->owner->name);
    char *failure = NULL;
    RdReply *reply =
        rt_lock_call(conn, 3, (const char *const[]){"ZREM", key, conn->id}, &failure);
    rd_reply_free(reply);
    free(key);
    return failure;
}

// Whether another connection holds the lock.
static char *rt_lock_held(RtConn *conn, bool *held) {
    char *key = text_format("destrier:lock:%s", conn->owner->name);
    char *failure = NULL;
    RdReply *reply = rt_lock_call(conn, 2, (const char *const[]){"GET", key}, &failure);
    free(key);
    *held = reply != NULL && reply->kind == '$' && strcmp(reply->text, conn->id) != 0;
    rd_reply_free(reply);
    return failure;
}

// Lists `conn` as running, then looks at the lock, both asked at once.
static char *rt_running_and_lock(RtConn *conn, bool *held) {
    char *running = text_format("destrier:running:%s", conn->owner->name);
    char *lock = text_format("destrier:lock:%s", conn->owner->name);
    char until[32];
    snprintf(until, sizeof until, "%" PRId64, milliseconds_now() + RT_LOCK_MILLISECONDS);
    rd_queue(conn->redis, 4, (const char *const[]){"ZADD", running, until, conn->id}, NULL);
    rd_queue(conn->redis, 2, (const char *const[]){"GET", lock}, NULL);
    free(running);
    free(lock);
    char *failure = NULL;
    RdReply *listed = rd_flush(conn->redis) ? rd_read(conn->redis) : NULL;
    RdReply *holder = listed != NULL ? rd_read(conn->redis) : NULL;
    if (holder == NULL) {
        conn->broken = true;
        failure = copy_text("the connection to Redis broke");
    } else if (listed->kind == '-' || holder->kind == '-') {
        failure = text_format("Redis refused a command: %s",
                              listed->kind == '-' ? listed->text : holder->text);
    } else {
        *held = holder->kind == '$' && strcmp(holder->text, conn->id) != 0;
    }
    conn->entered = listed != NULL && listed->kind != '-';
    rd_reply_free(listed);
    rd_reply_free(holder);
    return failure;
}

// Before a transaction: listed first, then the lock checked, so that a
// block starting to run alone and this one never miss each other.
static char *rt_enter(RtConn *conn) {
    if (conn->alone) {
        return NULL;
    }
    int64_t limit = milliseconds_now() + RT_LOCK_MILLISECONDS;
    for (;;) {
        bool held = false;
        char *failure = rt_running_and_lock(conn, &held);
        if (failure != NULL || !held || milliseconds_now() > limit) {
            return failure;
        }
        conn->entered = false;
        failure = rt_not_running(conn);
        while (failure == NULL && held && milliseconds_now() <= limit) {
            struct timespec pause = {0, 2 * 1000 * 1000};
            nanosleep(&pause, NULL);
            failure = rt_lock_held(conn, &held);
        }
        if (failure != NULL) {
            return failure;
        }
    }
}

static void rt_leave(RtConn *conn) {
    if (conn->entered) {
        conn->entered = false;
        free(rt_not_running(conn));
    }
}

static char *rt_lock_take(RtConn *conn) {
    rt_leave(conn);
    char *key = text_format("destrier:lock:%s", conn->owner->name);
    char *running = text_format("destrier:running:%s", conn->owner->name);
    char milliseconds[16];
    snprintf(milliseconds, sizeof milliseconds, "%d", RT_LOCK_MILLISECONDS);
    int64_t limit = milliseconds_now() + RT_LOCK_MILLISECONDS;
    char *failure = NULL;
    while (failure == NULL) {
        RdReply *reply = rt_lock_call(
            conn, 6, (const char *const[]){"SET", key, conn->id, "NX", "PX", milliseconds},
            &failure);
        bool taken = reply != NULL && reply->kind == '+';
        rd_reply_free(reply);
        if (taken) {
            conn->alone = true;
            break;
        }
        if (failure == NULL && milliseconds_now() > limit) {
            failure = text_format("the lock of %s stayed taken", conn->owner->name);
        }
        struct timespec pause = {0, 2 * 1000 * 1000};
        nanosleep(&pause, NULL);
    }
    // Then the transactions running end.
    while (failure == NULL && milliseconds_now() <= limit) {
        char now[32];
        snprintf(now, sizeof now, "(%" PRId64, milliseconds_now());
        RdReply *reply =
            rt_lock_call(conn, 4, (const char *const[]){"ZCOUNT", running, now, "+inf"}, &failure);
        bool any = reply != NULL && reply->number > 0;
        rd_reply_free(reply);
        if (!any) {
            break;
        }
        struct timespec pause = {0, 1000 * 1000};
        nanosleep(&pause, NULL);
    }
    free(key);
    free(running);
    return failure;
}

static void rt_lock_give_back(RtConn *conn) {
    if (!conn->alone) {
        return;
    }
    conn->alone = false;
    char *key = text_format("destrier:lock:%s", conn->owner->name);
    bool held = false;
    char *failure = rt_lock_held(conn, &held);
    if (failure == NULL && !held) {
        RdReply *reply = rt_lock_call(conn, 2, (const char *const[]){"DEL", key}, &failure);
        rd_reply_free(reply);
    }
    free(failure);
    free(key);
}

// ----- Running statements ------------------------------------------------------------------

static void rt_cached_free(Rt *rt) {
    for (size_t index = 0; index < rt->cached_count; index++) {
        rt_result_free(rt->cached[index].result);
    }
    free(rt->cached);
    rt->cached = NULL;
    rt->cached_count = 0;
    for (size_t index = 0; index < rt->in_list_count; index++) {
        RtInList *list = &rt->in_lists[index];
        for (size_t each = 0; each < list->count; each++) {
            destrier_release(list->sorted[each]);
        }
        free(list->sorted);
    }
    free(rt->in_lists);
    rt->in_lists = NULL;
    rt->in_list_count = 0;
}

// Runs one statement: reads are watched when `watch`; writes are held.
static char *rt_statement(RtConn *conn, Parsed *parsed, List *parameters, Cells *cells,
                          int64_t *columns, int64_t *changed, bool watch) {
    jmp_buf fail;
    Rt rt = {0};
    rt.conn = conn;
    rt.meta = atomic_load_explicit(&conn->owner->schema_meta, memory_order_acquire);
    rt.parameters = parameters;
    rt.fail = &fail;
    rt.watch = watch;
    if (destrier_setjmp(fail) != 0) {
        rt_cached_free(&rt);
        for (size_t index = 0; index < rt.inserting_count; index++) {
            destrier_release(rt.inserting[index]);
        }
        free(rt.inserting);
        return rt.failure != NULL ? rt.failure : copy_text("the statement failed");
    }
    if (parsed->kind == S_SELECT) {
        RtResult *result = rt_select(&rt, parsed->select, NULL);
        for (size_t index = 0; index < result->rows * result->columns; index++) {
            cells_add(cells, result->cells[index]);
        }
        *columns = (int64_t)result->columns;
        free(result->cells);
        free(result);
    } else if (parsed->kind == S_INSERT) {
        *changed = rt_insert(&rt, parsed, cells, columns);
    } else if (parsed->kind == S_UPDATE) {
        *changed = rt_update(&rt, parsed, cells, columns);
    } else {
        *changed = rt_delete(&rt, parsed);
    }
    rt_cached_free(&rt);
    return NULL;
}

// Runs `commit` (or UNWATCH) with a failure caught.
static char *rt_finish(RtConn *conn, bool commit, bool *conflict) {
    jmp_buf fail;
    Rt rt = {0};
    rt.conn = conn;
    rt.meta = atomic_load_explicit(&conn->owner->schema_meta, memory_order_acquire);
    rt.fail = &fail;
    *conflict = false;
    if (destrier_setjmp(fail) != 0) {
        return rt.failure;
    }
    if (commit) {
        *conflict = !rt_commit(&rt);
    } else if (conn->watching) {
        RdReply *reply = rt_call(&rt, 1, (const char *const[]){"UNWATCH"}, NULL);
        rd_reply_free(reply);
        rt_unwatched(conn);
    }
    return NULL;
}

#define RT_CONFLICT "another client changed what this transaction read on Redis"

static char *rt_transaction_statement(RtConn *conn, Parsed *parsed) {
    switch (parsed->action) {
    case 'B': {
        char *failure = rt_enter(conn);
        if (failure != NULL) {
            return failure;
        }
        rt_forget(conn);
        conn->in_transaction = true;
        conn->migrating = false;
        return NULL;
    }
    case 'K':
        return rt_lock_take(conn);
    case 'U':
        rt_lock_give_back(conn);
        return NULL;
    case 'C':
    case 'R': {
        bool conflict = false;
        char *failure = rt_finish(conn, parsed->action == 'C', &conflict);
        rt_forget(conn);
        rt_leave(conn);
        conn->in_transaction = false;
        conn->migrating = false;
        if (failure == NULL && conflict) {
            if (current_group != NULL) {
                atomic_conflict = true;
            }
            failure = copy_text(RT_CONFLICT);
        }
        return failure;
    }
    case 'S':
        if (conn->savepoint_count < 64) {
            RtSavepoint *mark = &conn->savepoints[conn->savepoint_count++];
            snprintf(mark->name, sizeof mark->name, "%s", parsed->savepoint);
            mark->journal = conn->journal_count;
        }
        return NULL;
    case 'L':
    case 'T':
        for (int index = conn->savepoint_count - 1; index >= 0; index--) {
            RtSavepoint *mark = &conn->savepoints[index];
            if (strcmp(mark->name, parsed->savepoint) != 0) {
                continue;
            }
            if (parsed->action == 'T') {
                rt_undo(conn, mark->journal);
            }
            // Those after it end; it ends too when released.
            conn->savepoint_count = parsed->action == 'T' ? index + 1 : index;
            return NULL;
        }
        return NULL;
    default:
        return NULL;
    }
}

// ----- The schema's commands ---------------------------------------------------------------

typedef struct RtCommand {
    RtConn *conn;
    jmp_buf *fail;
    char *failure;
} RtCommand;

static RdReply *rtc_call(RtCommand *command, size_t count, const char *const *words,
                         const size_t *lengths) {
    RdReply *reply = rd_call(command->conn->redis, count, words, lengths);
    if (reply == NULL) {
        command->conn->broken = true;
        command->failure = copy_text("the connection to Redis broke");
        destrier_longjmp(*command->fail, 1);
    }
    if (reply->kind == '-') {
        command->failure = text_format("Redis refused a command: %s", reply->text);
        rd_reply_free(reply);
        destrier_longjmp(*command->fail, 1);
    }
    return reply;
}

typedef void (*RtEachKey)(RtCommand *command, const char *key, size_t length, void *context);

// Each key matching `pattern`.
static void rtc_scan(RtCommand *command, const char *pattern, RtEachKey each, void *context) {
    char cursor[32] = "0";
    // The keys first, then what is done with them: SCAN may give a key
    // again once renamed.
    Text keys = {0};
    size_t count = 0;
    do {
        RdReply *reply = rtc_call(
            command, 6,
            (const char *const[]){"SCAN", cursor, "MATCH", pattern, "COUNT", "1000"}, NULL);
        if (reply->kind != '*' || reply->count < 2) {
            rd_reply_free(reply);
            break;
        }
        snprintf(cursor, sizeof cursor, "%s",
                 reply->items[0]->text != NULL ? reply->items[0]->text : "0");
        RdReply *found = reply->items[1];
        for (size_t index = 0; index < found->count; index++) {
            uint32_t length = (uint32_t)found->items[index]->length;
            text_add(&keys, (const char *)&length, sizeof length);
            text_add(&keys, found->items[index]->text, length);
            count++;
        }
        rd_reply_free(reply);
    } while (strcmp(cursor, "0") != 0);
    size_t at = 0;
    for (size_t index = 0; index < count; index++) {
        uint32_t length;
        memcpy(&length, keys.bytes + at, sizeof length);
        at += sizeof length;
        char *key = allocate_bytes(length + 1);
        memcpy(key, keys.bytes + at, length);
        key[length] = '\0';
        at += length;
        each(command, key, length, context);
        free(key);
    }
    free(keys.bytes);
}

static void rtc_delete_key(RtCommand *command, const char *key, size_t length, void *context) {
    (void)context;
    RdReply *reply = rtc_call(command, 2, (const char *const[]){"UNLINK", key},
                              (const size_t[]){6, length});
    rd_reply_free(reply);
}

typedef struct RtRename {
    size_t from_length;
    const char *to;
} RtRename;

static void rtc_rename_key(RtCommand *command, const char *key, size_t length, void *context) {
    RtRename *rename = context;
    Text target = {0};
    text_add_c(&target, rename->to);
    text_add(&target, key + rename->from_length, length - rename->from_length);
    RdReply *reply = rtc_call(command, 3, (const char *const[]){"RENAME", key, target.bytes},
                              (const size_t[]){6, length, target.length});
    rd_reply_free(reply);
    free(target.bytes);
}

static void rtc_mark_reshaped(RtConn *conn, const char *table) {
    for (size_t index = 0; index < conn->reshaped_count; index++) {
        if (strcmp(conn->reshaped[index], table) == 0) {
            return;
        }
    }
    conn->reshaped = realloc(conn->reshaped, (conn->reshaped_count + 1) * sizeof(char *));
    if (conn->reshaped == NULL) {
        out_of_memory();
    }
    conn->reshaped[conn->reshaped_count++] = copy_text(table);
}

static void rtc_drop(RtCommand *command, const char *table) {
    char *pattern = text_format("t:%s:*", table);
    rtc_scan(command, pattern, rtc_delete_key, NULL);
    free(pattern);
}

// The ids of a table's rows.
static void rtc_ids(RtCommand *command, const char *table, RtIds *ids) {
    char *key = text_format("t:%s:ids", table);
    RdReply *reply = rtc_call(command, 4, (const char *const[]){"ZRANGE", key, "0", "-1"}, NULL);
    rt_ids_of(ids, reply);
    rd_reply_free(reply);
    free(key);
}

// A migration's change to a field of every row of `table`: dropped, or
// renamed to `to`, or, in the rows without it, given `value`.
static void rtc_field(RtCommand *command, const char *table, const char *field, const char *to,
                      String *value) {
    RtIds ids = {0};
    rtc_ids(command, table, &ids);
    for (size_t row = 0; row < ids.count; row++) {
        char *key = text_format("t:%s:%" PRId64, table, ids.items[row]);
        if (value != NULL) {
            // A null value is a field left out.
            if (!rt_is_null(value)) {
                rd_reply_free(rtc_call(command, 4,
                                       (const char *const[]){"HSETNX", key, field, value->bytes},
                                       (const size_t[]){6, strlen(key), strlen(field),
                                                        (size_t)value->length}));
            }
            free(key);
            continue;
        }
        if (to != NULL) {
            RdReply *old = rtc_call(command, 3, (const char *const[]){"HGET", key, field}, NULL);
            if (old->kind == '$') {
                rd_reply_free(rtc_call(command, 4,
                                       (const char *const[]){"HSET", key, to, old->text},
                                       (const size_t[]){4, strlen(key), strlen(to), old->length}));
            }
            rd_reply_free(old);
        }
        rd_reply_free(rtc_call(command, 3, (const char *const[]){"HDEL", key, field}, NULL));
        free(key);
    }
    free(ids.items);
    rtc_mark_reshaped(command->conn, table);
}

// A table's indexes made again from its rows (the values kept as its
// columns' kinds), after a migration.
static void rtc_reindex(RtCommand *command, MetaTable *meta) {
    char *pattern = text_format("t:%s:v:*", meta->name);
    rtc_scan(command, pattern, rtc_delete_key, NULL);
    free(pattern);
    pattern = text_format("t:%s:n:*", meta->name);
    rtc_scan(command, pattern, rtc_delete_key, NULL);
    free(pattern);
    RtIds ids = {0};
    rtc_ids(command, meta->name, &ids);
    for (size_t row = 0; row < ids.count; row++) {
        char *key = text_format("t:%s:%" PRId64, meta->name, ids.items[row]);
        char id[32];
        snprintf(id, sizeof id, "%" PRId64, ids.items[row]);
        RdReply *reply = rtc_call(command, 2, (const char *const[]){"HGETALL", key}, NULL);
        for (size_t index = 0; index < meta->count; index++) {
            MetaColumn *column = &meta->columns[index];
            String *value = NULL;
            for (size_t each = 0; reply->kind == '*' && each + 1 < reply->count; each += 2) {
                RdReply *field = reply->items[each];
                RdReply *held = reply->items[each + 1];
                if (field->text != NULL && strcmp(field->text, column->name) == 0 &&
                    held->length > 0) {
                    value = tagged(held->text[0], held->text + 1, held->length - 1);
                }
            }
            String *kept = value != NULL ? rt_as_kind(value, column->kind) : rt_null();
            if (value != NULL && !rt_same(value, kept)) {
                RdReply *done = rtc_call(
                    command, 4, (const char *const[]){"HSET", key, column->name, kept->bytes},
                    (const size_t[]){4, strlen(key), strlen(column->name), (size_t)kept->length});
                rd_reply_free(done);
            }
            if (value != NULL) {
                destrier_release(value);
            }
            if (rt_indexed(column)) {
                Text set = {0};
                rt_value_key(&set, meta->name, column->name, kept);
                RdReply *done = rtc_call(command, 3, (const char *const[]){"SADD", set.bytes, id},
                                         (const size_t[]){4, set.length, strlen(id)});
                rd_reply_free(done);
                free(set.bytes);
                if (rt_number_kind(column->kind) && !rt_is_null(kept)) {
                    char *sorted = text_format("t:%s:n:%s", meta->name, column->name);
                    Text score = {0};
                    real_text(&score, rt_number(kept));
                    done = rtc_call(command, 4,
                                    (const char *const[]){"ZADD", sorted, score.bytes, id}, NULL);
                    rd_reply_free(done);
                    free(score.bytes);
                    free(sorted);
                }
            }
            destrier_release(kept);
        }
        rd_reply_free(reply);
        free(key);
    }
    free(ids.items);
}

// Whether `text` is one of the commands below.
static bool rt_is_schema_command(const char *text) {
    return strncmp(text, "TABLE ", 6) == 0 || strncmp(text, "FIELD ", 6) == 0;
}

// A change of the schema, as the `redis` backend writes a migration's
// (src/sql/backend/redis.rs):
//
//     TABLE DROP <table>
//     TABLE RENAME <table> <new name>
//     FIELD DROP <table> <field>
//     FIELD RENAME <table> <field> <new name>
//     FIELD ADD <table> <field> <value of the rows there are, as JSON>
static char *rt_schema_command(RtConn *conn, const char *text) {
    char *copy = copy_text(text);
    char *words[5] = {0};
    size_t count = 0;
    for (char *at = copy; at != NULL && count < 5;) {
        words[count++] = at;
        // The value, last, may hold spaces.
        char *space = count < 5 ? strchr(at, ' ') : NULL;
        if (space != NULL) {
            *space++ = '\0';
        }
        at = space;
    }
    bool of_table = strcmp(words[0], "TABLE") == 0;
    const char *what = count > 1 ? words[1] : "";
    const char *table = words[2];
    jmp_buf fail;
    RtCommand command = {conn, &fail, NULL};
    if (destrier_setjmp(fail) != 0) {
        free(copy);
        return command.failure;
    }
    if (conn->in_transaction) {
        // Reads after it in the migration are not watched: it changes
        // what they would watch.
        conn->migrating = true;
    }
    char *failure = NULL;
    if (of_table && count == 3 && strcmp(what, "DROP") == 0) {
        rtc_drop(&command, table);
    } else if (of_table && count == 4 && strcmp(what, "RENAME") == 0) {
        char *from = text_format("t:%s:", table);
        char *target = text_format("t:%s:", words[3]);
        char *pattern = text_format("t:%s:*", table);
        rtc_drop(&command, words[3]);
        RtRename rename = {strlen(from), target};
        rtc_scan(&command, pattern, rtc_rename_key, &rename);
        rtc_mark_reshaped(conn, words[3]);
        free(from);
        free(target);
        free(pattern);
    } else if (!of_table && count == 4 && strcmp(what, "DROP") == 0) {
        rtc_field(&command, table, words[3], NULL, NULL);
    } else if (!of_table && count == 5 && strcmp(what, "RENAME") == 0) {
        rtc_field(&command, table, words[3], words[4], NULL);
    } else if (!of_table && count == 5 && strcmp(what, "ADD") == 0) {
        String *value = json_default(words[4]);
        rtc_field(&command, table, words[3], NULL, value);
        destrier_release(value);
    } else {
        failure = text_format("Redis cannot run the command `%s`", text);
    }
    free(copy);
    return failure;
}

// The key keeping a database's schema description.
static char *rt_schema_key(RtConn *conn) {
    return text_format("destrier:schema:%s", conn->owner->name);
}

// A schema's description: what the driver enforces from now on. Tables a
// migration reshaped get their indexes again, and the description is
// kept as the database's.
static char *rt_description(RtConn *conn, const char *text) {
    schema_meta_set(conn->owner, text);
    SchemaMeta *meta = atomic_load_explicit(&conn->owner->schema_meta, memory_order_acquire);
    jmp_buf fail;
    RtCommand command = {conn, &fail, NULL};
    if (destrier_setjmp(fail) != 0) {
        return command.failure;
    }
    for (size_t index = 0; index < conn->reshaped_count; index++) {
        MetaTable *table = meta_table(meta, conn->reshaped[index]);
        if (table != NULL) {
            rtc_reindex(&command, table);
        }
        free(conn->reshaped[index]);
        conn->reshaped[index] = NULL;
    }
    conn->reshaped_count = 0;
    char *key = rt_schema_key(conn);
    RdReply *reply = rtc_call(&command, 3, (const char *const[]){"SET", key, text}, NULL);
    rd_reply_free(reply);
    free(key);
    return NULL;
}

// ----- The driver ------------------------------------------------------------------------

static char *redis_tables_connect(Database *database, Connection *connection) {
    RdAddress address;
    memset(&address, 0, sizeof address);
    char *failure = rd_address_parse(database->address, &address);
    Redis *redis = failure == NULL ? rd_open(&address, &failure) : NULL;
    rd_address_free(&address);
    if (redis == NULL) {
        char *message = text_format("cannot connect to Redis: %s",
                                    failure != NULL ? failure : "unknown reason");
        free(failure);
        return message;
    }
    RtConn *conn = calloc(1, sizeof(RtConn));
    if (conn == NULL) {
        out_of_memory();
    }
    conn->redis = redis;
    conn->owner = database;
    unsigned char random[16];
    if (destrier_random_bytes(random, sizeof random) != 0) {
        memset(random, 0, sizeof random);
        snprintf((char *)random, sizeof random, "%ld", (long)getpid());
    }
    for (size_t index = 0; index < sizeof random; index++) {
        snprintf(conn->id + index * 2, 3, "%02x", random[index]);
    }
    connection->handle = conn;
    return NULL;
}

static void redis_tables_disconnect(Connection *connection) {
    RtConn *conn = connection->handle;
    if (conn == NULL) {
        return;
    }
    rt_forget(conn);
    rt_leave(conn);
    rt_lock_give_back(conn);
    free(conn->changes);
    free(conn->change_slots);
    free(conn->journal);
    rt_unwatched(conn);
    free(conn->watched);
    free(conn->rows);
    for (size_t index = 0; index < conn->reshaped_count; index++) {
        free(conn->reshaped[index]);
    }
    free(conn->reshaped);
    rd_close(conn->redis);
    free(conn);
}

static bool rt_vector_search(Connection *connection, const char *statement, List *parameters,
                             Expected *expected, Cells *cells, int64_t *columns, int64_t *changed,
                             char **failure);

static char *redis_tables_execute(Connection *connection, const char *statement,
                                  List *parameters, Expected *expected, Cells *cells,
                                  int64_t *columns, int64_t *changed) {
    (void)expected;
    RtConn *conn = connection->handle;
    const char *start = statement;
    while (isspace((unsigned char)*start)) {
        start++;
    }
    // `DESTRIER_REDIS_LOG=1`: each statement the driver runs, to stderr.
    static _Atomic int logging = -1;
    if (atomic_load_explicit(&logging, memory_order_relaxed) < 0) {
        const char *value = getenv("DESTRIER_REDIS_LOG");
        atomic_store_explicit(&logging, value != NULL && strcmp(value, "1") == 0,
                              memory_order_relaxed);
    }
    if (atomic_load_explicit(&logging, memory_order_relaxed) == 1) {
        fprintf(stderr, "redis %s: %.300s\n", conn->owner->name, start);
    }
    char *failure = NULL;
    if (*start == '#' || strncmp(start, "collection ", 11) == 0) {
        failure = rt_description(conn, start);
        connection->broken = conn->broken;
        return failure;
    }
    if (rt_is_schema_command(start)) {
        failure = rt_schema_command(conn, start);
        connection->broken = conn->broken;
        return failure;
    }
    // A search by an indexed vector column, on the rows its graph proposes
    // (vectors.c).
    if (start[0] == 'S' && strstr(start, "destrier_vector_distance(") != NULL &&
        rt_vector_search(connection, start, parameters, expected, cells, columns, changed,
                         &failure)) {
        return failure;
    }
    Parsed *parsed = NULL;
    failure = statement_parsed(start, &parsed);
    if (failure != NULL) {
        return failure;
    }
    if (parsed->kind == S_TRANSACTION) {
        failure = rt_transaction_statement(conn, parsed);
        connection->broken = conn->broken;
        return failure;
    }
    if (atomic_load_explicit(&conn->owner->schema_meta, memory_order_acquire) == NULL) {
        // No description given yet (applying migrations): the one kept.
        char *key = rt_schema_key(conn);
        RdReply *reply = rd_call(conn->redis, 2, (const char *const[]){"GET", key}, NULL);
        free(key);
        if (reply != NULL && reply->kind == '$') {
            schema_meta_set(conn->owner, reply->text);
        }
        rd_reply_free(reply);
    }
    bool writes = parsed->kind != S_SELECT;
    if (conn->in_transaction) {
        // A failed write leaves nothing of itself behind.
        size_t mark = conn->journal_count;
        failure = rt_statement(conn, parsed, parameters, cells, columns, changed,
                               !conn->migrating);
        if (writes && failure != NULL) {
            rt_undo(conn, mark);
        }
        connection->broken = conn->broken;
        return failure;
    }
    if (!writes) {
        failure = rt_statement(conn, parsed, parameters, cells, columns, changed, false);
        rt_forget(conn);
        connection->broken = conn->broken;
        return failure;
    }
    // A write on its own: all or nothing, tried again when another client
    // changed what it read.
    for (int tries = 0;; tries++) {
        failure = rt_statement(conn, parsed, parameters, cells, columns, changed, true);
        bool conflict = false;
        char *ended = rt_finish(conn, failure == NULL, &conflict);
        rt_forget(conn);
        if (failure == NULL) {
            failure = ended;
        } else {
            free(ended);
        }
        if (failure != NULL || !conflict || conn->broken) {
            break;
        }
        if (tries >= RT_TRIES) {
            failure = copy_text(RT_CONFLICT);
            break;
        }
        cells_free(cells);
        *columns = 0;
        *changed = 0;
        struct timespec pause = {0, (long)(1 + tries % 8) * 1000 * 1000};
        nanosleep(&pause, NULL);
    }
    connection->broken = conn->broken;
    return failure;
}

static char *redis_tables_compare(Connection *connection, const char *schema, const char *name,
                                  bool *empty) {
    RtConn *conn = connection->handle;
    char *creation = schema_section(schema, DRIVER_REDIS);
    if (creation[0] == '!') {
        char *message = text_format("%s cannot be kept on Redis: %s", name, creation + 1);
        free(creation);
        return message;
    }
    free(creation);
    char *expected = schema_section(schema, SECTION_EXPECTED(DRIVER_REDIS));
    schema_meta_set(conn->owner, expected);
    *empty = false;
    char *key = rt_schema_key(conn);
    RdReply *reply = rd_call(conn->redis, 2, (const char *const[]){"GET", key}, NULL);
    free(key);
    if (reply == NULL || reply->kind == '-') {
        char *message = text_format("cannot read the schema of %s: %s", name,
                                    reply == NULL ? "the connection to Redis broke"
                                                  : reply->text);
        connection->broken = reply == NULL;
        conn->broken = reply == NULL;
        rd_reply_free(reply);
        free(expected);
        return message;
    }
    char *failure = NULL;
    if (reply->kind != '$') {
        *empty = true;
    } else {
        char *found_copy = copy_text(reply->text);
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
    rd_reply_free(reply);
    free(expected);
    return failure;
}

static char *redis_tables_create(Connection *connection, const char *schema, const char *name,
                                 const char *also) {
    RtConn *conn = connection->handle;
    char *creation = schema_section(schema, DRIVER_REDIS);
    char *failure = script_run(connection, creation, "\x1f");
    free(creation);
    if (failure == NULL && also != NULL) {
        failure = script_run(connection, also, ";\n");
    }
    if (failure == NULL) {
        char *expected = schema_section(schema, SECTION_EXPECTED(DRIVER_REDIS));
        failure = rt_description(conn, expected);
        free(expected);
    }
    if (failure != NULL) {
        char *message = text_format("cannot create the tables of %s: %s", name, failure);
        free(failure);
        return message;
    }
    return NULL;
}

// ----- Vector indexes kept by the program (vectors.c) ---------------------------------------
//
// Every write to a table with an indexed vector column adds the row's id to
// the stream `t:<table>:vchanges` (in the same MULTI/EXEC, keeping about the
// last 100,000). The graph keeps the id of the last entry it took in: a
// search reads the entries after it, then the vectors of the rows they
// name. A graph whose last entry is gone from the stream (trimmed) is built
// again. A transaction's own rows, held here until it commits, are added
// to those the graph proposes.

#define RT_VECTOR_CHANGES_KEPT "100000"
#define RT_VECTOR_BATCH 1000

// Whether `table` has an indexed vector column.
static bool rt_vector_indexed(RtConn *conn, const char *table) {
    VectorIndexes *indexes = conn->owner != NULL ? conn->owner->vectors : NULL;
    for (size_t at = 0; indexes != NULL && at < indexes->count; at++) {
        if (strcmp(indexes->items[at].table, table) == 0) {
            return true;
        }
    }
    return false;
}

// Queues the stream entry of a changed row (in MULTI).
static void rt_queue_vector_change(Rt *rt, const char *table, int64_t key, size_t *queued) {
    if (!rt_vector_indexed(rt->conn, table)) {
        return;
    }
    char *stream = text_format("t:%s:vchanges", table);
    char id[32];
    snprintf(id, sizeof id, "%" PRId64, key);
    rt_send(rt, queued, 8,
            (const char *const[]){"XADD", stream, "MAXLEN", "~", RT_VECTOR_CHANGES_KEPT, "*",
                                  "id", id},
            NULL);
    free(stream);
}

static RdReply *rt_vector_call(RtConn *conn, size_t count, const char *const *words,
                               char **failure) {
    RdReply *reply = rd_call(conn->redis, count, words, NULL);
    if (reply == NULL) {
        conn->broken = true;
        *failure = copy_text("the connection to Redis broke");
        return NULL;
    }
    if (reply->kind == '-') {
        *failure = text_format("Redis refused a command: %s", reply->text);
        rd_reply_free(reply);
        return NULL;
    }
    return reply;
}

// Reads the vectors of rows `ids` of the index's table, in batches, into
// `rows` (an id and its vector's text, NULL for none).
typedef struct RtVectorRows {
    int64_t *ids;
    char **texts;
    size_t count;
} RtVectorRows;

static void rt_vector_rows_free(RtVectorRows *rows) {
    for (size_t at = 0; at < rows->count; at++) {
        free(rows->texts[at]);
    }
    free(rows->ids);
    free(rows->texts);
    memset(rows, 0, sizeof(RtVectorRows));
}

static char *rt_vector_read(RtConn *conn, VectorIndex *index, const int64_t *ids, size_t count,
                            RtVectorRows *rows) {
    rows->ids = calloc(count + 1, sizeof(int64_t));
    rows->texts = calloc(count + 1, sizeof(char *));
    if (rows->ids == NULL || rows->texts == NULL) {
        out_of_memory();
    }
    for (size_t start = 0; start < count; start += RT_VECTOR_BATCH) {
        size_t end = start + RT_VECTOR_BATCH < count ? start + RT_VECTOR_BATCH : count;
        for (size_t at = start; at < end; at++) {
            char *key = rt_key(index->table, ids[at]);
            rd_queue(conn->redis, 3, (const char *const[]){"HGET", key, index->column}, NULL);
            free(key);
        }
        if (!rd_flush(conn->redis)) {
            conn->broken = true;
            return copy_text("the connection to Redis broke");
        }
        for (size_t at = start; at < end; at++) {
            RdReply *reply = rd_read(conn->redis);
            if (reply == NULL) {
                conn->broken = true;
                return copy_text("the connection to Redis broke");
            }
            rows->ids[rows->count] = ids[at];
            rows->texts[rows->count] = reply->kind == '$' && reply->length > 1 &&
                                               reply->text[0] == 'v'
                                           ? copy_text(reply->text + 1)
                                           : NULL;
            rows->count++;
            rd_reply_free(reply);
        }
    }
    return NULL;
}

static void rt_vector_apply(RtVectorRows *rows, Hnsw *graph) {
    for (size_t at = 0; at < rows->count; at++) {
        const char *text = rows->texts[at];
        vector_index_take(graph, rows->ids[at], text, text != NULL ? strlen(text) : 0);
    }
}

// Builds the graph from every row: the stream's last entry first (one is
// added when it has none), so that no change made while the rows are read
// is missed.
static char *rt_vector_build(RtConn *conn, VectorIndex *index) {
    char *stream = text_format("t:%s:vchanges", index->table);
    char *failure = NULL;
    RdReply *last = rt_vector_call(
        conn, 6, (const char *const[]){"XREVRANGE", stream, "+", "-", "COUNT", "1"}, &failure);
    char *seen = NULL;
    if (last != NULL && last->kind == '*' && last->count == 1 && last->items[0]->count >= 1) {
        seen = copy_text(last->items[0]->items[0]->text);
    } else if (last != NULL) {
        RdReply *added = rt_vector_call(
            conn, 8,
            (const char *const[]){"XADD", stream, "MAXLEN", "~", RT_VECTOR_CHANGES_KEPT, "*",
                                  "id", "0"},
            &failure);
        if (added != NULL && added->kind == '$') {
            seen = copy_text(added->text);
        }
        rd_reply_free(added);
    }
    rd_reply_free(last);
    free(stream);
    if (failure != NULL || seen == NULL) {
        free(seen);
        return failure != NULL ? failure : copy_text("Redis gave no stream entry");
    }
    char *ids_key = text_format("t:%s:ids", index->table);
    RdReply *all =
        rt_vector_call(conn, 4, (const char *const[]){"ZRANGE", ids_key, "0", "-1"}, &failure);
    free(ids_key);
    if (all == NULL) {
        free(seen);
        return failure;
    }
    int64_t *ids = calloc(all->count + 1, sizeof(int64_t));
    if (ids == NULL) {
        out_of_memory();
    }
    for (size_t at = 0; at < all->count; at++) {
        ids[at] = strtoll(all->items[at]->text, NULL, 10);
    }
    size_t count = all->count;
    rd_reply_free(all);
    RtVectorRows rows = {0};
    failure = rt_vector_read(conn, index, ids, count, &rows);
    free(ids);
    if (failure != NULL) {
        rt_vector_rows_free(&rows);
        free(seen);
        return failure;
    }
    Hnsw graph;
    hnsw_init(&graph, index->kind);
    rt_vector_apply(&rows, &graph);
    rt_vector_rows_free(&rows);
    pthread_rwlock_wrlock(&index->lock);
    hnsw_free(&index->graph);
    index->graph = graph;
    index->built = true;
    free(index->seen_text);
    index->seen_text = seen;
    pthread_rwlock_unlock(&index->lock);
    return NULL;
}

// Builds the graph on `connection`, a connection of the pool (the
// background build, `vector_index_build_later` in sql.c).
static char *redis_tables_vector_build(Connection *connection, VectorIndex *index) {
    RtConn *conn = connection->handle;
    char *failure = rt_vector_build(conn, index);
    connection->broken = conn->broken;
    return failure;
}

static char *rt_vector_sync(RtConn *conn, VectorIndex *index, bool background);

// Takes in the changes made since the graph's last one, however many, on
// `connection` (the background build).
static char *redis_tables_vector_sync(Connection *connection, VectorIndex *index) {
    RtConn *conn = connection->handle;
    char *failure = rt_vector_sync(conn, index, true);
    connection->broken = conn->broken;
    return failure;
}

// Rebuilds the graph in the background, searches reading every row
// meanwhile, unless a build after `seen` already replaced it.
static char *rt_vector_rebuild(RtConn *conn, VectorIndex *index, const char *seen) {
    pthread_rwlock_wrlock(&index->lock);
    if (seen == NULL || (index->seen_text != NULL && strcmp(index->seen_text, seen) == 0)) {
        index->built = false;
    }
    pthread_rwlock_unlock(&index->lock);
    vector_index_build_later(conn->owner, index);
    return copy_text("the index is being built");
}

// Brings the graph up to date with the table's stream of changes. A graph
// not built, or whose changes were trimmed, is built in the background; one
// with many deleted nodes keeps serving while its successor is built.
static char *rt_vector_sync(RtConn *conn, VectorIndex *index, bool background) {
    pthread_rwlock_rdlock(&index->lock);
    bool built = index->built && index->seen_text != NULL;
    bool worn = vector_index_worn(index);
    char *seen = built ? copy_text(index->seen_text) : NULL;
    pthread_rwlock_unlock(&index->lock);
    if (!built) {
        vector_index_build_later(conn->owner, index);
        return copy_text("the index is being built");
    }
    if (worn) {
        vector_index_build_later(conn->owner, index);
    }
    char *stream = text_format("t:%s:vchanges", index->table);
    char *after = text_format("(%s", seen);
    char batch[16];
    snprintf(batch, sizeof batch, "%d", 10 * RT_VECTOR_BATCH);
    char *failure = NULL;
    RdReply *entries = rt_vector_call(
        conn, 6, (const char *const[]){"XRANGE", stream, after, "+", "COUNT", batch}, &failure);
    free(after);
    if (entries == NULL || entries->kind != '*' || entries->count == 0) {
        rd_reply_free(entries);
        free(stream);
        free(seen);
        return failure;
    }
    // The last entry taken in must still be there: else entries after it
    // were trimmed before this program read them.
    RdReply *kept = rt_vector_call(
        conn, 6, (const char *const[]){"XRANGE", stream, seen, seen, "COUNT", "1"}, &failure);
    bool lost = kept == NULL || kept->kind != '*' || kept->count == 0;
    rd_reply_free(kept);
    free(stream);
    bool more = entries->count >= (size_t)(10 * RT_VECTOR_BATCH);
    if (!background && failure == NULL && !lost && entries->count > VECTOR_SYNC_INLINE) {
        // Many changes (rows loaded in bulk): taken in in the background.
        rd_reply_free(entries);
        free(seen);
        vector_index_build_later(conn->owner, index);
        return copy_text("the index is taking in many changes");
    }
    if (failure != NULL || lost || more) {
        rd_reply_free(entries);
        free(failure);
        failure = rt_vector_rebuild(conn, index, seen);
        free(seen);
        return failure;
    }
    int64_t *ids = calloc(entries->count + 1, sizeof(int64_t));
    if (ids == NULL) {
        out_of_memory();
    }
    size_t count = 0;
    for (size_t at = 0; at < entries->count; at++) {
        RdReply *entry = entries->items[at];
        if (entry->count >= 2 && entry->items[1]->count >= 2) {
            ids[count++] = strtoll(entry->items[1]->items[1]->text, NULL, 10);
        }
    }
    RdReply *newest = entries->items[entries->count - 1];
    char *last = copy_text(newest->count >= 1 ? newest->items[0]->text : seen);
    rd_reply_free(entries);
    RtVectorRows rows = {0};
    failure = rt_vector_read(conn, index, ids, count, &rows);
    free(ids);
    if (failure == NULL) {
        pthread_rwlock_wrlock(&index->lock);
        // Unless another search took these entries in meanwhile.
        if (index->seen_text != NULL && strcmp(index->seen_text, seen) == 0) {
            rt_vector_apply(&rows, &index->graph);
            free(index->seen_text);
            index->seen_text = last;
            last = NULL;
        }
        pthread_rwlock_unlock(&index->lock);
    }
    rt_vector_rows_free(&rows);
    free(last);
    free(seen);
    return failure;
}

typedef struct RtVectorRun {
    Connection *connection;
    List *parameters;
    Expected *expected;
} RtVectorRun;

static char *rt_vector_run(void *context, const char *narrowed, Cells *cells, int64_t *columns,
                           int64_t *changed) {
    RtVectorRun *run = context;
    return redis_tables_execute(run->connection, narrowed, run->parameters, run->expected, cells,
                                columns, changed);
}

// A search by an indexed vector column, on the rows the graph proposes and
// the transaction's own: false when the index cannot serve it.
static bool rt_vector_search(Connection *connection, const char *statement, List *parameters,
                             Expected *expected, Cells *cells, int64_t *columns, int64_t *changed,
                             char **failure) {
    RtConn *conn = connection->handle;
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
    char *error = rt_vector_sync(conn, index, false);
    if (error != NULL) {
        if (sql_log()) {
            fprintf(stderr, "sql %s: the vector index of %s.%s is not used: %s\n",
                    database->name, index->table, index->column, error);
        }
        free(error);
        connection->broken = conn->broken;
        return false;
    }
    int64_t *extra = calloc(conn->change_count + 1, sizeof(int64_t));
    if (extra == NULL) {
        out_of_memory();
    }
    size_t extra_count = 0;
    for (size_t at = 0; at < conn->change_count; at++) {
        RtChange *change = &conn->changes[at];
        if (change->current != NULL && strcmp(change->table, index->table) == 0) {
            extra[extra_count++] = change->key;
        }
    }
    char *condition = text_format("destrier_nearest(%s\"id\")", search.qualifier);
    char *narrowed = vector_search_narrowed(statement, &search, condition);
    free(condition);
    RtVectorRun run = {connection, parameters, expected};
    bool served = vector_search_run(database, index, &search, numbers, dims, extra, extra_count,
                                    narrowed, rt_vector_run, &run, cells, columns, changed,
                                    failure);
    free(narrowed);
    free(extra);
    return served;
}
