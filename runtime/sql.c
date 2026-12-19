// ----- Library: SQL databases ----------------------------------------------
//
// Included at the end of runtime.c (with DESTRIER_SQL defined) in programs that
// use the `sql` module. SQLite comes from the bundled amalgamation
// (runtime/sqlite), compiled once into the archive `dst` links in; Postgres
// is spoken to over its wire protocol, written here.
//
// Generated code runs every statement through `destrier_sql_run`, giving the
// database's name and location, its schema (the statements that create it,
// for each kind of database), the tables the compiler worked out that the
// statement may touch, the statement, and its parameters.
//
// Values cross between Destrier and here as text with a one-letter tag: `n`
// none, `i42` an Int, `r1.5` a Float, `ttext` a String, `b1` a Bool. A
// result is a flat list: the number of columns, the number of rows changed,
// the number of rows, then every cell, row after row.

#include <ctype.h>
#include <setjmp.h>
#include <netdb.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <pthread.h>
#include <stdarg.h>
#include <strings.h>
#include <sys/socket.h>
#include <strings.h>
#include <sys/un.h>

// ----- SQLite's interface, as far as it is used -------------------------------

typedef struct sqlite3 sqlite3;
typedef struct sqlite3_stmt sqlite3_stmt;
int sqlite3_open_v2(const char *filename, sqlite3 **db, int flags, const char *vfs);
int sqlite3_close_v2(sqlite3 *db);
const char *sqlite3_errmsg(sqlite3 *db);
int sqlite3_exec(sqlite3 *db, const char *sql, int (*callback)(void *, int, char **, char **),
                 void *argument, char **error);
void sqlite3_free(void *pointer);
int sqlite3_busy_timeout(sqlite3 *db, int milliseconds);
int sqlite3_prepare_v2(sqlite3 *db, const char *sql, int bytes, sqlite3_stmt **statement,
                       const char **tail);
int sqlite3_step(sqlite3_stmt *statement);
int sqlite3_finalize(sqlite3_stmt *statement);
int sqlite3_bind_parameter_count(sqlite3_stmt *statement);
const char *sqlite3_bind_parameter_name(sqlite3_stmt *statement, int index);
int sqlite3_bind_int64(sqlite3_stmt *statement, int index, long long value);
int sqlite3_bind_double(sqlite3_stmt *statement, int index, double value);
int sqlite3_bind_text(sqlite3_stmt *statement, int index, const char *text, int bytes,
                      void (*destructor)(void *));
int sqlite3_bind_null(sqlite3_stmt *statement, int index);
int sqlite3_column_count(sqlite3_stmt *statement);
int sqlite3_column_type(sqlite3_stmt *statement, int column);
long long sqlite3_column_int64(sqlite3_stmt *statement, int column);
double sqlite3_column_double(sqlite3_stmt *statement, int column);
const unsigned char *sqlite3_column_text(sqlite3_stmt *statement, int column);
int sqlite3_column_bytes(sqlite3_stmt *statement, int column);
long long sqlite3_changes64(sqlite3 *db);
int sqlite3_set_authorizer(sqlite3 *db,
                           int (*authorize)(void *, int, const char *, const char *,
                                            const char *, const char *),
                           void *argument);
int sqlite3_get_autocommit(sqlite3 *db);
int sqlite3_reset(sqlite3_stmt *statement);
int sqlite3_stmt_readonly(sqlite3_stmt *statement);
typedef struct sqlite3_context sqlite3_context;
typedef struct sqlite3_value sqlite3_value;
int sqlite3_create_function_v2(sqlite3 *db, const char *name, int arguments, int encoding,
                               void *data,
                               void (*function)(sqlite3_context *, int, sqlite3_value **),
                               void (*step)(sqlite3_context *, int, sqlite3_value **),
                               void (*final)(sqlite3_context *), void (*destroy)(void *));
int sqlite3_value_type(sqlite3_value *value);
const unsigned char *sqlite3_value_text(sqlite3_value *value);
int sqlite3_value_bytes(sqlite3_value *value);
void *sqlite3_user_data(sqlite3_context *context);
void sqlite3_result_null(sqlite3_context *context);
void sqlite3_result_text(sqlite3_context *context, const char *text, int bytes,
                         void (*destructor)(void *));
void sqlite3_result_error_nomem(sqlite3_context *context);
void sqlite3_result_error(sqlite3_context *context, const char *message, int bytes);
void sqlite3_result_double(sqlite3_context *context, double value);
void *sqlite3_get_auxdata(sqlite3_context *context, int argument);
void sqlite3_set_auxdata(sqlite3_context *context, int argument, void *data,
                         void (*destructor)(void *));

#define SQLITE_OK 0
#define SQLITE_DENY 1
#define SQLITE_ROW 100
#define SQLITE_DONE 101
#define SQLITE_OPEN_READWRITE 0x00000002
#define SQLITE_OPEN_CREATE 0x00000004
#define SQLITE_OPEN_URI 0x00000040
#define SQLITE_OPEN_NOMUTEX 0x00008000
#define SQLITE_INTEGER 1
#define SQLITE_FLOAT 2
#define SQLITE_TEXT 3
#define SQLITE_BLOB 4
#define SQLITE_NULL 5
#define SQLITE_DELETE 9
#define SQLITE_INSERT 18
#define SQLITE_READ 20
#define SQLITE_UPDATE 23
#define SQLITE_TRANSIENT ((void (*)(void *))-1)
#define SQLITE_UTF8 1
#define SQLITE_DETERMINISTIC 0x000000800
#define SQLITE_INNOCUOUS 0x000200000

// ----- Growing text -------------------------------------------------------------

typedef struct Text {
    char *bytes;
    size_t length;
    size_t capacity;
} Text;

static void text_add(Text *text, const char *bytes, size_t length) {
    if (text->length + length + 1 > text->capacity) {
        size_t capacity = text->capacity == 0 ? 128 : text->capacity;
        while (capacity < text->length + length + 1) {
            capacity *= 2;
        }
        text->bytes = realloc(text->bytes, capacity);
        if (text->bytes == NULL) {
            out_of_memory();
        }
        text->capacity = capacity;
    }
    memcpy(text->bytes + text->length, bytes, length);
    text->length += length;
    text->bytes[text->length] = '\0';
}

static void text_add_c(Text *text, const char *bytes) {
    text_add(text, bytes, strlen(bytes));
}

static char *text_format(const char *format, ...) {
    va_list arguments;
    va_start(arguments, format);
    va_list again;
    va_copy(again, arguments);
    int length = vsnprintf(NULL, 0, format, arguments);
    va_end(arguments);
    char *result = allocate_bytes((size_t)length + 1);
    vsnprintf(result, (size_t)length + 1, format, again);
    va_end(again);
    return result;
}

// ----- Results --------------------------------------------------------------------

// Formats `value` in decimal, as `%lld` does, into `out` (at least 21
// bytes); gives the length.
static size_t integer_text(long long value, char *out) {
    char digits[24];
    size_t count = 0;
    unsigned long long magnitude =
        value < 0 ? 0ULL - (unsigned long long)value : (unsigned long long)value;
    do {
        digits[count++] = (char)('0' + magnitude % 10);
        magnitude /= 10;
    } while (magnitude != 0);
    size_t length = 0;
    if (value < 0) {
        out[length++] = '-';
    }
    while (count > 0) {
        out[length++] = digits[--count];
    }
    out[length] = '\0';
    return length;
}

// The cells of a result, gathered before they become a Destrier list.
typedef struct Cells {
    String **items;
    size_t count;
    size_t capacity;
} Cells;

static void cells_add(Cells *cells, String *cell) {
    if (cells->count == cells->capacity) {
        cells->capacity = cells->capacity == 0 ? 64 : cells->capacity * 2;
        cells->items = realloc(cells->items, cells->capacity * sizeof(String *));
        if (cells->items == NULL) {
            out_of_memory();
        }
    }
    cells->items[cells->count++] = cell;
}

static String *tagged(char tag, const char *bytes, size_t length) {
    String *string = destrier_allocate((int64_t)sizeof(String) + (int64_t)length + 2, NULL);
    string->length = (int64_t)length + 1;
    string->bytes[0] = tag;
    memcpy(string->bytes + 1, bytes, length);
    string->bytes[length + 1] = '\0';
    return string;
}

static String *tagged_c(char tag, const char *text) {
    return tagged(tag, text, strlen(text));
}

static void cells_free(Cells *cells) {
    for (size_t index = 0; index < cells->count; index++) {
        destrier_release(cells->items[index]);
    }
    free(cells->items);
    cells->items = NULL;
    cells->count = cells->capacity = 0;
}

static List *cells_list(Cells *cells, int64_t columns, int64_t changed, const TypeInfo *info) {
    int64_t rows = columns > 0 ? (int64_t)cells->count / columns : 0;
    List *list = destrier_list_new(info, (int64_t)cells->count + 3);
    int64_t header[3] = {columns, changed, rows};
    for (int index = 0; index < 3; index++) {
        char number[32];
        integer_text(header[index], number);
        String *text = string_from_c(number);
        memcpy(list->data + (size_t)index * sizeof(String *), &text, sizeof(String *));
    }
    if (cells->count > 0) {
        memcpy(list->data + 3 * sizeof(String *), cells->items, cells->count * sizeof(String *));
    }
    free(cells->items);
    cells->items = NULL;
    cells->count = cells->capacity = 0;
    return list;
}

// ----- What a statement may touch -------------------------------------------------

// `user:r order:w`: the tables the compiler expects a statement to read or
// write, triggers, cascades and views included. Read for every statement
// run, so a statement of a few tables allocates nothing: the names go in
// `small` and the lists in `few`, past which they are allocated.
#define EXPECTED_FEW 8

typedef struct Expected {
    char **names;
    bool *writes;
    size_t count;
    // The first table touched that was not expected, for the error.
    char *unexpected;
    bool unexpected_write;
    // The text it was read from (borrowed), which with the statement names
    // a prepared statement kept for the next run (see `sqlite_prepare`).
    const char *text;
    // The names, each ended by '\0': `small` or allocated.
    char *buffer;
    char small[160];
    char *few_names[EXPECTED_FEW];
    bool few_writes[EXPECTED_FEW];
} Expected;

// Reads `tables` into `expected`, which `expected_free` then lets go of.
// `expected` is not moved meanwhile: it points into itself.
static void expected_parse(Expected *expected, const char *tables) {
    expected->names = expected->few_names;
    expected->writes = expected->few_writes;
    expected->count = 0;
    expected->unexpected = NULL;
    expected->unexpected_write = false;
    expected->text = tables;
    size_t length = strlen(tables);
    size_t words = 1;
    for (const char *cursor = tables; *cursor != '\0'; cursor++) {
        words += *cursor == ' ';
    }
    expected->buffer = length < sizeof expected->small ? expected->small
                                                        : allocate_bytes(length + 1);
    if (words > EXPECTED_FEW) {
        expected->names = malloc(words * sizeof(char *));
        expected->writes = malloc(words * sizeof(bool));
        if (expected->names == NULL || expected->writes == NULL) {
            out_of_memory();
        }
    }
    char *out = expected->buffer;
    const char *cursor = tables;
    while (*cursor != '\0') {
        while (*cursor == ' ') {
            cursor++;
        }
        const char *end = cursor;
        while (*end != '\0' && *end != ' ') {
            end++;
        }
        if (end > cursor) {
            const char *colon = end;
            while (colon > cursor && *colon != ':') {
                colon--;
            }
            size_t name = (size_t)(colon > cursor ? colon - cursor : end - cursor);
            memcpy(out, cursor, name);
            out[name] = '\0';
            expected->names[expected->count] = out;
            expected->writes[expected->count] = colon > cursor && colon[1] == 'w';
            expected->count++;
            out += name + 1;
        }
        cursor = end;
    }
}

static void expected_free(Expected *expected) {
    if (expected->buffer != expected->small) {
        free(expected->buffer);
    }
    if (expected->names != expected->few_names) {
        free(expected->names);
        free(expected->writes);
    }
    free(expected->unexpected);
}

// Whether the statement may touch `table` that way; remembers the first
// that it may not.
static bool expected_allows(Expected *expected, const char *table, bool write) {
    for (size_t index = 0; index < expected->count; index++) {
        if (strcasecmp(expected->names[index], table) == 0 &&
            (!write || expected->writes[index])) {
            return true;
        }
    }
    if (expected->unexpected == NULL) {
        expected->unexpected = copy_text(table);
        expected->unexpected_write = write;
    }
    return false;
}

static char *unexpected_message(Expected *expected) {
    return text_format("the statement %s table \"%s\", which the declared schema does not "
                       "lead it to; the database does not match the schema",
                       expected->unexpected_write ? "writes" : "reads", expected->unexpected);
}

// ----- Connections and pools ------------------------------------------------------

// The kinds of database, in the order of the compiler's backends
// (src/sql/backend/mod.rs, BACKENDS), which is the order of their sections
// in a schema's text. DRIVER_INVALID: a `connect` URL of no known kind;
// every use fails.
enum {
    DRIVER_SQLITE,
    DRIVER_POSTGRES,
    DRIVER_MYSQL,
    DRIVER_MARIADB,
    DRIVER_MONGO,
    DRIVER_REDIS,
    DRIVER_INVALID
};
#define DRIVER_COUNT 6

// The sections of a schema's text (src/sql/schema.rs, `sections`): each
// driver's statements creating it, then each driver's query describing an
// existing database and the description expected, then the history of
// migrations, then each driver's statements adding the admin's accounts.
#define SECTION_CHECK(driver) (DRIVER_COUNT + 2 * (driver))
#define SECTION_EXPECTED(driver) (DRIVER_COUNT + 2 * (driver) + 1)
#define SECTION_HISTORY (3 * DRIVER_COUNT)
#define SECTION_ADDED(driver) (3 * DRIVER_COUNT + 1 + (driver))
// Then the indexes derived from the program's queries (spec item 158): each
// driver's statements creating them, their names, each driver's query
// listing those a database has.
#define SECTION_INDEXES(driver) (4 * DRIVER_COUNT + 1 + (driver))
#define SECTION_INDEX_NAMES (5 * DRIVER_COUNT + 1)
#define SECTION_INDEX_LIST(driver) (5 * DRIVER_COUNT + 2 + (driver))
// Then the vector columns with an index (`(index)`), a line `table column
// kind` each, for the drivers whose index the program keeps (vectors.c).
#define SECTION_VECTORS (6 * DRIVER_COUNT + 2)

static bool driver_is_mysql(int driver) {
    return driver == DRIVER_MYSQL || driver == DRIVER_MARIADB;
}

// MongoDB and Redis: no SQL of their own; they run the statements' SQL
// (mongo.c, redis_tables.c), and their schema changes are not undone.
static bool driver_is_document(int driver) {
    return driver == DRIVER_MONGO || driver == DRIVER_REDIS;
}

typedef struct Connection {
    int driver;
    void *handle;
    // The database it connects to.
    struct Database *database;
    // The connection failed: it is closed instead of going back to the pool.
    bool broken;
    struct Connection *next;
} Connection;

typedef struct Database {
    char *name;
    int driver;
    char *address;
    pthread_mutex_t lock;
    // Whether the schema was created or checked.
    bool ready;
    // A `:memory:` SQLite database: one in-memory database of this
    // program (SQLite's `memdb`), which every connection of the pool opens
    // by name. Its readers and its writer exclude each other (it has no
    // WAL), so they take turns here (see `reader_take`). `anchor` is a
    // connection that is never used, which keeps the database alive even
    // when every other one is closed.
    bool memory;
    void *anchor;
    // SQLite: whether a statement or an atomic group of this program is
    // writing (`BEGIN IMMEDIATE` to its end). Others wait for it here,
    // woken as soon as it ends, rather than in SQLite's busy handler, which
    // sleeps up to 100 ms between tries (see `writer_take`).
    bool writing;
    pthread_cond_t writer_free;
    // `:memory:` only: the statements and transactions reading the
    // database, and the writers waiting for them to end (new readers wait
    // behind those).
    int readers;
    int writers_waiting;
    pthread_cond_t readers_done;
    pthread_cond_t reader_free;
    Connection *idle;
    // How many statements of this program wrote each table, so that rows
    // fetched ahead for a loop are fetched again once their table changed.
    char **version_tables;
    int64_t *versions;
    size_t version_count;
    // While migrations are applied: the connection they use, in their
    // transaction, which the statements of `data` blocks share in turn.
    Connection *migration;
    pthread_mutex_t migration_lock;
    // `dst migrate` prints what it does.
    bool report;
    // MySQL, MariaDB: the migration being applied, and the changes of the
    // schema it made, which its failure does not undo (said at exit).
    char *migrating;
    char *changed_schema;
    int applied;
    // MongoDB: the schema's description (struct MongoMeta, mongo.c).
    struct MongoMeta *_Atomic mongo_meta;
    // SQLite, MongoDB, Redis: the vector indexes the program keeps
    // (vectors.c), read from the schema when it is ready.
    struct VectorIndexes *vectors;
    struct Database *next;
} Database;

// Databases are only ever added, at the front, so every statement finds its
// own without the lock; adding one takes it.
static pthread_mutex_t databases_lock = PTHREAD_MUTEX_INITIALIZER;
static Database *_Atomic databases = NULL;

static Database *database_find(const char *name) {
    Database *database = atomic_load_explicit(&databases, memory_order_acquire);
    while (database != NULL && strcmp(database->name, name) != 0) {
        database = database->next;
    }
    return database;
}

static char *test_database_address(const char *name, int driver, const char *address);

static Database *database_for(const char *name, const char *driver, const char *address) {
    Database *database = database_find(name);
    if (database != NULL) {
        return database;
    }
    pthread_mutex_lock(&databases_lock);
    database = database_find(name);
    if (database == NULL) {
        database = allocate_bytes(sizeof(Database));
        memset(database, 0, sizeof(Database));
        database->name = copy_text(name);
        database->driver = strcmp(driver, "postgres") == 0  ? DRIVER_POSTGRES
                           : strcmp(driver, "sqlite") == 0  ? DRIVER_SQLITE
                           : strcmp(driver, "mysql") == 0   ? DRIVER_MYSQL
                           : strcmp(driver, "mariadb") == 0 ? DRIVER_MARIADB
                           : strcmp(driver, "mongo") == 0   ? DRIVER_MONGO
                           : strcmp(driver, "redis") == 0   ? DRIVER_REDIS
                                                            : DRIVER_INVALID;
        char *test_address = test_database_address(name, database->driver, address);
        if (test_address != NULL) {
            address = test_address;
        }
        database->address = copy_text(address);
        free(test_address);
        database->memory =
            database->driver == DRIVER_SQLITE && strcmp(address, ":memory:") == 0;
        pthread_mutex_init(&database->lock, NULL);
        pthread_cond_init(&database->writer_free, NULL);
        pthread_cond_init(&database->readers_done, NULL);
        pthread_cond_init(&database->reader_free, NULL);
        pthread_mutex_init(&database->migration_lock, NULL);
        database->next = atomic_load_explicit(&databases, memory_order_relaxed);
        atomic_store_explicit(&databases, database, memory_order_release);
    }
    pthread_mutex_unlock(&databases_lock);
    return database;
}

// Counts a write to each table the statement may write.
static void database_wrote(Database *database, Expected *expected) {
    bool writes = false;
    for (size_t index = 0; index < expected->count; index++) {
        writes = writes || expected->writes[index];
    }
    if (!writes) {
        return;
    }
    pthread_mutex_lock(&database->lock);
    for (size_t index = 0; index < expected->count; index++) {
        if (!expected->writes[index]) {
            continue;
        }
        size_t found = 0;
        while (found < database->version_count &&
               strcmp(database->version_tables[found], expected->names[index]) != 0) {
            found++;
        }
        if (found == database->version_count) {
            database->version_tables =
                realloc(database->version_tables, (found + 1) * sizeof(char *));
            database->versions = realloc(database->versions, (found + 1) * sizeof(int64_t));
            if (database->version_tables == NULL || database->versions == NULL) {
                out_of_memory();
            }
            database->version_tables[found] = copy_text(expected->names[index]);
            database->versions[found] = 0;
            database->version_count++;
        }
        database->versions[found]++;
    }
    pthread_mutex_unlock(&database->lock);
}

// The number of writes so far to the tables listed.
static int64_t database_version(Database *database, Expected *expected) {
    int64_t total = 0;
    pthread_mutex_lock(&database->lock);
    for (size_t index = 0; index < expected->count; index++) {
        for (size_t found = 0; found < database->version_count; found++) {
            if (strcmp(database->version_tables[found], expected->names[index]) == 0) {
                total += database->versions[found];
            }
        }
    }
    pthread_mutex_unlock(&database->lock);
    return total;
}

// The driver's operations. Each returns NULL on success, or the error's
// message, which the caller frees.
static char *sqlite_connect(Database *database, Connection *connection);
static void sqlite_disconnect(Connection *connection);
static char *sqlite_execute(Connection *connection, const char *statement, List *parameters,
                            Expected *expected, Cells *cells, int64_t *columns,
                            int64_t *changed);
static char *sqlite_compare(Connection *connection, const char *schema, const char *name,
                            bool *empty);
static char *sqlite_create(Connection *connection, const char *schema, const char *name,
                           const char *also);
static char *sqlite_execute_gated(Connection *connection, const char *statement,
                                  List *parameters, Expected *expected, Cells *cells,
                                  int64_t *columns, int64_t *changed, Database *gate);
static char *postgres_connect(Database *database, Connection *connection);
static void postgres_disconnect(Connection *connection);
static char *postgres_execute(Connection *connection, const char *statement, List *parameters,
                              Expected *expected, Cells *cells, int64_t *columns,
                              int64_t *changed);
static const char *postgres_aborted(Connection *connection);
static void postgres_guard(Connection *connection, bool guard);
static char *postgres_compare(Connection *connection, const char *schema, const char *name,
                              bool *empty);
static char *postgres_create(Connection *connection, const char *schema, const char *name,
                             const char *also);
static char *mysql_connect(Database *database, Connection *connection);
static void mysql_disconnect(Connection *connection);
static char *mysql_execute(Connection *connection, const char *statement, List *parameters,
                           Expected *expected, Cells *cells, int64_t *columns,
                           int64_t *changed);
static char *mysql_compare(Connection *connection, const char *schema, const char *name,
                           bool *empty);
static char *mysql_create(Connection *connection, const char *schema, const char *name,
                          const char *also);
static char *mongo_connect(Database *database, Connection *connection);
static void mongo_disconnect(Connection *connection);
static char *mongo_execute(Connection *connection, const char *statement, List *parameters,
                           Expected *expected, Cells *cells, int64_t *columns,
                           int64_t *changed);
static char *mongo_compare(Connection *connection, const char *schema, const char *name,
                           bool *empty);
static char *mongo_create(Connection *connection, const char *schema, const char *name,
                          const char *also);
// Tables kept in Redis: redis_tables.c, included at the end of redis.c,
// which every program using the `sql` module is built with.
static char *redis_tables_connect(Database *database, Connection *connection);
static void redis_tables_disconnect(Connection *connection);
static char *redis_tables_execute(Connection *connection, const char *statement,
                                  List *parameters, Expected *expected, Cells *cells,
                                  int64_t *columns, int64_t *changed);
static char *redis_tables_compare(Connection *connection, const char *schema, const char *name,
                                  bool *empty);
static char *redis_tables_create(Connection *connection, const char *schema, const char *name,
                                 const char *also);
static char *schema_ready(Database *database, Connection *connection, const char *schema);
static void indexes_made(Database *database, Connection *connection, const char *schema);
static void vectors_made(Database *database, Connection *connection, const char *schema);
static void database_open_later(Database *database, const char *schema);
struct VectorIndex;
static void vector_index_build_later(Database *database, struct VectorIndex *index);

static char *driver_execute(Connection *connection, const char *statement, List *parameters,
                            Expected *expected, Cells *cells, int64_t *columns,
                            int64_t *changed) {
    if (connection->driver == DRIVER_SQLITE) {
        return sqlite_execute(connection, statement, parameters, expected, cells, columns,
                              changed);
    }
    if (driver_is_mysql(connection->driver)) {
        return mysql_execute(connection, statement, parameters, expected, cells, columns,
                             changed);
    }
    if (connection->driver == DRIVER_MONGO) {
        return mongo_execute(connection, statement, parameters, expected, cells, columns,
                             changed);
    }
    if (connection->driver == DRIVER_REDIS) {
        return redis_tables_execute(connection, statement, parameters, expected, cells, columns,
                                    changed);
    }
    return postgres_execute(connection, statement, parameters, expected, cells, columns,
                            changed);
}

// A plain statement with no parameters and no result, such as `COMMIT`.
static char *driver_command(Connection *connection, const char *statement) {
    Cells cells = {0};
    int64_t columns = 0;
    int64_t changed = 0;
    char *error = driver_execute(connection, statement, NULL, NULL, &cells, &columns, &changed);
    cells_free(&cells);
    return error;
}

static void connection_close(Connection *connection) {
    if (connection->driver == DRIVER_SQLITE) {
        sqlite_disconnect(connection);
    } else if (driver_is_mysql(connection->driver)) {
        mysql_disconnect(connection);
    } else if (connection->driver == DRIVER_MONGO) {
        mongo_disconnect(connection);
    } else if (connection->driver == DRIVER_REDIS) {
        redis_tables_disconnect(connection);
    } else {
        postgres_disconnect(connection);
    }
    free(connection);
}

// ----- Test databases --------------------------------------------------------------
//
// Under `dst test` (spec item 148), `DESTRIER_TEST_FOLDER` names a folder
// of the test's own, and each database the test uses is a fresh one of the
// kind declared, which the program creates the tables of as it does for
// any empty database: a SQLite file in that folder (`:memory:` stays as it
// is, being fresh already), or, for Postgres, a database made on the same
// server for this process and dropped when it ends.

typedef struct TestDatabase {
    // The declared URL, through which the database is made and dropped.
    char *server;
    char *name;
    struct TestDatabase *next;
} TestDatabase;

static TestDatabase *test_databases = NULL;

// Runs one statement on the database the URL names, outside any pool.
static char *postgres_once(const char *address, const char *statement) {
    Database database;
    memset(&database, 0, sizeof(Database));
    database.driver = DRIVER_POSTGRES;
    database.address = (char *)address;
    Connection *connection = allocate_bytes(sizeof(Connection));
    memset(connection, 0, sizeof(Connection));
    connection->driver = DRIVER_POSTGRES;
    char *error = postgres_connect(&database, connection);
    if (error != NULL) {
        free(connection);
        return error;
    }
    error = driver_command(connection, statement);
    connection_close(connection);
    return error;
}

static void drop_test_databases(void) {
    for (TestDatabase *test = test_databases; test != NULL; test = test->next) {
        char *statement = text_format("DROP DATABASE IF EXISTS \"%s\" WITH (FORCE)", test->name);
        char *error = postgres_once(test->server, statement);
        if (error != NULL) {
            fprintf(stderr, "warning: cannot drop the test database %s: %s\n", test->name, error);
            free(error);
        }
        free(statement);
    }
}

// The address a test uses in place of `address`, or NULL outside tests.
static char *test_database_address(const char *name, int driver, const char *address) {
    const char *folder = getenv("DESTRIER_TEST_FOLDER");
    if (folder == NULL || folder[0] == '\0') {
        return NULL;
    }
    if (driver == DRIVER_SQLITE) {
        if (strcmp(address, ":memory:") == 0) {
            return NULL;
        }
        return text_format("%s/%s.db", folder, name);
    }
    if (driver != DRIVER_POSTGRES) {
        return NULL;
    }
    // `dst_test_<process>_<time>_<database>`, in small letters, at most 63.
    char made[64];
    int length = snprintf(made, sizeof made, "dst_test_%ld_%ld_", (long)getpid(),
                          (long)time(NULL) % 100000);
    for (const char *cursor = name; *cursor != '\0' && length < 63; cursor++) {
        char character = *cursor;
        made[length++] = isalnum((unsigned char)character) ? (char)tolower((unsigned char)character)
                                                           : '_';
    }
    made[length] = '\0';
    char *statement = text_format("CREATE DATABASE \"%s\"", made);
    char *error = postgres_once(address, statement);
    free(statement);
    if (error != NULL) {
        fflush(stdout);
        fprintf(stderr, "error: cannot make a test database for %s on its server: %s\n", name,
                error);
        free(error);
        exit(1);
    }
    TestDatabase *test = allocate_bytes(sizeof(TestDatabase));
    test->server = copy_text(address);
    test->name = copy_text(made);
    test->next = test_databases;
    if (test_databases == NULL) {
        atexit(drop_test_databases);
    }
    test_databases = test;
    return text_format("%s%sdbname=%s", address, strchr(address, '?') != NULL ? "&" : "?", made);
}

// Takes a connection from the pool, opening one if none is idle, and sets
// up or checks the schema on first use.
static char *connection_take(Database *database, const char *schema, Connection **out) {
    pthread_mutex_lock(&database->lock);
    Connection *connection = database->idle;
    if (connection != NULL) {
        database->idle = connection->next;
    }
    // No schema: a connection for applying migrations, which sets up the
    // schema itself.
    bool ready = database->ready || schema == NULL;
    // The first user keeps the lock while it creates or checks the schema,
    // so that no one else sees it half done.
    if (ready) {
        pthread_mutex_unlock(&database->lock);
    }
    char *error = NULL;
    if (connection == NULL) {
        connection = allocate_bytes(sizeof(Connection));
        memset(connection, 0, sizeof(Connection));
        connection->driver = database->driver;
        connection->database = database;
        error = database->driver == DRIVER_SQLITE     ? sqlite_connect(database, connection)
                : database->driver == DRIVER_POSTGRES ? postgres_connect(database, connection)
                : driver_is_mysql(database->driver)   ? mysql_connect(database, connection)
                : database->driver == DRIVER_MONGO    ? mongo_connect(database, connection)
                : database->driver == DRIVER_REDIS
                    ? redis_tables_connect(database, connection)
                    : text_format("unknown database URL `%s`: it starts with sqlite:, "
                                  "postgres://, mysql://, mariadb://, mongodb://, redis:// or "
                                  "rediss://",
                                  database->address);
        if (error != NULL) {
            free(connection);
            connection = NULL;
        }
    }
    if (!ready) {
        if (error == NULL) {
            error = schema_ready(database, connection, schema);
            if (error == NULL) {
                indexes_made(database, connection, schema);
                vectors_made(database, connection, schema);
                database->ready = true;
            }
        }
        pthread_mutex_unlock(&database->lock);
    }
    if (error != NULL) {
        if (connection != NULL) {
            connection_close(connection);
        }
        return error;
    }
    *out = connection;
    return NULL;
}

static void connection_give_back(Database *database, Connection *connection, bool broken) {
    if (broken) {
        connection_close(connection);
        return;
    }
    pthread_mutex_lock(&database->lock);
    connection->next = database->idle;
    database->idle = connection;
    pthread_mutex_unlock(&database->lock);
}

// ----- Transactions of atomic groups -----------------------------------------------

// SQLite runs one writer at a time. The writing statements and atomic
// groups of this program take turns here first: each waits for the one
// before it to end and starts at once after, where SQLite alone would have
// it sleep and try again. As long as SQLite's busy timeout, then it goes on
// to SQLite, which decides as before (another program may hold the database
// too). A `:memory:` database has no WAL, so there a writer also waits for
// the readers to end, and readers wait for the writer (`reader_take`).
#define WRITER_PATIENCE_SECONDS 30

static struct timespec patience_limit(void) {
    struct timespec limit;
    clock_gettime(CLOCK_REALTIME, &limit);
    limit.tv_sec += WRITER_PATIENCE_SECONDS;
    return limit;
}

static void writer_take(Database *database) {
    struct timespec limit = patience_limit();
    pthread_mutex_lock(&database->lock);
    database->writers_waiting++;
    while (database->writing) {
        if (pthread_cond_timedwait(&database->writer_free, &database->lock, &limit) != 0) {
            break;
        }
    }
    database->writing = true;
    database->writers_waiting--;
    while (database->memory && database->readers > 0) {
        if (pthread_cond_timedwait(&database->readers_done, &database->lock, &limit) != 0) {
            break;
        }
    }
    pthread_mutex_unlock(&database->lock);
}

static void writer_give_back(Database *database) {
    pthread_mutex_lock(&database->lock);
    database->writing = false;
    pthread_cond_signal(&database->writer_free);
    if (database->memory) {
        pthread_cond_broadcast(&database->reader_free);
    }
    pthread_mutex_unlock(&database->lock);
}

// `:memory:` only: a statement or a transaction that reads waits for the
// writer, and for those waiting to write, so that a stream of reads cannot
// keep a writer out. Reads run together, each on its own connection.
static void reader_take(Database *database) {
    struct timespec limit = patience_limit();
    pthread_mutex_lock(&database->lock);
    while (database->writing || database->writers_waiting > 0) {
        if (pthread_cond_timedwait(&database->reader_free, &database->lock, &limit) != 0) {
            break;
        }
    }
    database->readers++;
    pthread_mutex_unlock(&database->lock);
}

static void reader_give_back(Database *database) {
    pthread_mutex_lock(&database->lock);
    database->readers--;
    if (database->readers == 0) {
        pthread_cond_broadcast(&database->readers_done);
    }
    pthread_mutex_unlock(&database->lock);
}

typedef struct Transaction {
    Database *database;
    Connection *connection;
    // 0 for the transaction itself, in the outermost group; the number of
    // the savepoint for a group inside it.
    int savepoint;
    struct Transaction *next;
    // Holds the session lock that makes a try again run alone.
    bool alone;
    // MySQL, MariaDB: holds named locks (see `group_connection`).
    bool named;
    // Holds the database's turn to write (SQLite, see `writer_take`).
    bool writer;
    // Holds a turn to read (a `:memory:` SQLite database, `reader_take`).
    bool reader;
} Transaction;

#define ATOMIC_LOCK "1836413549"

// Ends a transaction's connection: gives back the lock it ran alone with,
// and its turn to write.
static void transaction_unlock(Transaction *transaction) {
    if (transaction->named) {
        free(driver_command(transaction->connection, "DO RELEASE_ALL_LOCKS()"));
    } else if (transaction->alone && driver_is_document(transaction->connection->driver)) {
        free(driver_command(transaction->connection, "DESTRIER UNLOCK"));
    } else if (transaction->alone) {
        free(driver_command(transaction->connection,
                            "SELECT pg_advisory_unlock(" ATOMIC_LOCK ")"));
    }
    if (transaction->writer) {
        writer_give_back(transaction->database);
        transaction->writer = false;
    }
    if (transaction->reader) {
        reader_give_back(transaction->database);
        transaction->reader = false;
    }
}

static _Atomic int savepoint_count = 0;

#define MYSQL_ATOMIC_SLOTS 16

static char mysql_every_slot[MYSQL_ATOMIC_SLOTS * 48 + 8];

static void mysql_every_slot_make(void) {
    Text text = {0};
    text_add_c(&text, "DO ");
    for (int slot = 0; slot < MYSQL_ATOMIC_SLOTS; slot++) {
        char part[48];
        snprintf(part, sizeof part, "%sGET_LOCK('destrier_atomic_%d', 60)", slot > 0 ? ", " : "",
                 slot);
        text_add_c(&text, part);
    }
    snprintf(mysql_every_slot, sizeof mysql_every_slot, "%s", text.bytes);
    free(text.bytes);
}

// The statement taking an atomic transaction's named locks on MySQL: one
// of the slots, or all of them for a transaction running again.
static const char *mysql_atomic_lock(bool all) {
    static pthread_once_t made = PTHREAD_ONCE_INIT;
    static _Atomic unsigned next_slot = 0;
    static _Thread_local char one[64];
    if (all) {
        pthread_once(&made, mysql_every_slot_make);
        return mysql_every_slot;
    }
    snprintf(one, sizeof one, "DO GET_LOCK('destrier_atomic_%u', 60)",
             atomic_fetch_add(&next_slot, 1) % MYSQL_ATOMIC_SLOTS);
    return one;
}

// `DESTRIER_SQL_LOG=1` prints each statement to stderr as it runs, and the
// statement that begins each atomic block's transaction.
static bool sql_log(void) {
    static _Atomic int log_statements = -1;
    int setting = atomic_load_explicit(&log_statements, memory_order_relaxed);
    if (setting < 0) {
        const char *value = getenv("DESTRIER_SQL_LOG");
        setting = value != NULL && strcmp(value, "1") == 0;
        atomic_store_explicit(&log_statements, setting, memory_order_relaxed);
    }
    return setting == 1;
}

// Whether the compiler found that `group`'s block cannot write `database`.
static bool group_reads_only(Group *group, const char *database) {
    const String *writes = group->writes;
    if (writes == NULL || strcmp(writes->bytes, "*") == 0) {
        return false;
    }
    size_t length = strlen(database);
    for (const char *line = writes->bytes; *line != '\0';) {
        const char *end = strchr(line, '\n');
        if (end == NULL) {
            return false;
        }
        if ((size_t)(end - line) == length && strncmp(line, database, length) == 0) {
            return false;
        }
        line = end + 1;
    }
    return true;
}

// The connection a group's statements on `database` use, beginning the
// transaction (in the outermost group) and a savepoint for each group inside
// it, as needed.
static char *group_connection(Database *database, const char *schema, Connection **out) {
    Group *found_in = NULL;
    Connection *connection = NULL;
    for (Group *group = current_group; group != NULL && found_in == NULL; group = group->parent) {
        for (Transaction *transaction = group->transactions; transaction != NULL;
             transaction = transaction->next) {
            if (transaction->database == database) {
                found_in = group;
                connection = transaction->connection;
                break;
            }
        }
    }
    if (found_in == current_group) {
        *out = connection;
        return NULL;
    }
    // The groups from just inside `found_in` (or the outermost one) down to
    // the current group.
    Group *chain[64];
    int depth = 0;
    for (Group *group = current_group; group != found_in && depth < 64; group = group->parent) {
        chain[depth++] = group;
    }
    int first = depth - 1;
    if (found_in == NULL) {
        // The transaction belongs to the outermost of these groups, whose
        // block holds the others. When it only reads the database, a SQLite
        // transaction is a plain `BEGIN`: it reads one snapshot, as if it
        // ran alone, and lets others read and write meanwhile. On Postgres
        // it is `READ ONLY DEFERRABLE` (below).
        bool reads_only = group_reads_only(chain[first], database->name);
        bool writer = database->driver == DRIVER_SQLITE && !reads_only;
        bool reader = database->memory && reads_only;
        if (writer) {
            writer_take(database);
        } else if (reader) {
            reader_take(database);
        }
        char *error = connection_take(database, schema, &connection);
        if (error != NULL) {
            if (writer) {
                writer_give_back(database);
            } else if (reader) {
                reader_give_back(database);
            }
            return error;
        }
        // SQLite lets one writing transaction run at a time; Postgres checks
        // that the transactions running together give what one after the
        // other would, and fails one that does not (it then runs again).
        //
        // To check, a serializable Postgres transaction keeps a predicate
        // lock on what it read until every transaction that overlapped it
        // has ended, in a table of fixed size (`max_pred_locks_per_
        // transaction` times the connections): under steady load, read-only
        // handlers alone filled it on a stock server ("out of shared
        // memory", issue #124). A block that only reads is `READ ONLY
        // DEFERRABLE` instead: it waits, if need be, for a snapshot no
        // running writer can make wrong, then reads it with no predicate
        // lock, and can neither fail nor make others fail. It still sees
        // what running alone would, as on SQLite. MySQL and MariaDB lock
        // what a serializable transaction reads, and fail one of two
        // transactions that would wait for each other.
        const char *begin =
            database->driver == DRIVER_SQLITE ? (reads_only ? "BEGIN" : "BEGIN IMMEDIATE")
            : driver_is_mysql(database->driver)
                ? "SET TRANSACTION ISOLATION LEVEL SERIALIZABLE; START TRANSACTION"
                : driver_is_document(database->driver) ? "BEGIN"
                : (reads_only ? "BEGIN ISOLATION LEVEL SERIALIZABLE READ ONLY DEFERRABLE"
                              : "BEGIN ISOLATION LEVEL SERIALIZABLE");
        // Every atomic transaction on Postgres first takes a lock shared
        // with the others. One running again after a conflict takes the
        // same lock alone before it begins, so that it waits for those
        // running to end and new ones wait for it: a block that keeps
        // meeting others (a row everyone changes) still gets through.
        // MongoDB and Redis have no such lock: a lock document (mongo.c)
        // or key (redis_tables.c) does the same.
        bool alone = atomic_retrying &&
                     (database->driver == DRIVER_POSTGRES || driver_is_document(database->driver));
        error = !alone                             ? NULL
                : driver_is_document(database->driver) ? driver_command(connection, "DESTRIER LOCK")
                                                   : driver_command(connection,
                                                                    "SELECT pg_advisory_lock(" ATOMIC_LOCK ")");
        // MySQL and MariaDB have no shared named lock: every atomic
        // transaction takes one of MYSQL_ATOMIC_SLOTS named locks, and one
        // running again takes them all, which does the same.
        bool named = driver_is_mysql(database->driver);
        if (named) {
            error = driver_command(connection, mysql_atomic_lock(atomic_retrying));
        }
        if (sql_log()) {
            fprintf(stderr, "sql %s: %s\n", database->name, begin);
        }
        if (error == NULL) {
            error = driver_command(connection, begin);
        }
        // A block that only reads cannot conflict, so it need not make way
        // for one running alone.
        if (error == NULL && database->driver == DRIVER_POSTGRES && !reads_only) {
            error = driver_command(connection,
                                   "SELECT pg_advisory_xact_lock_shared(" ATOMIC_LOCK ")");
        }
        if (error != NULL) {
            if (writer) {
                writer_give_back(database);
            } else if (reader) {
                reader_give_back(database);
            }
            connection_give_back(database, connection, true);
            return error;
        }
        Transaction *transaction = allocate_bytes(sizeof(Transaction));
        *transaction = (Transaction){database, connection, 0, chain[first]->transactions,
                                     alone, named, writer, reader};
        chain[first]->transactions = transaction;
        first--;
    }
    for (int index = first; index >= 0; index--) {
        int number = ++savepoint_count;
        char statement[64];
        snprintf(statement, sizeof statement, "SAVEPOINT destrier_%d", number);
        char *error = driver_command(connection, statement);
        if (error != NULL) {
            return error;
        }
        Transaction *transaction = allocate_bytes(sizeof(Transaction));
        *transaction = (Transaction){database,
                                     connection,
                                     number,
                                     chain[index]->transactions,
                                     false,
                                     false,
                                     false,
                                     false};
        chain[index]->transactions = transaction;
    }
    *out = connection;
    return NULL;
}

// Gives true when the commit failed because the transaction conflicted
// with another: it is rolled back, and the block can run again.
static bool sql_group_commit(Group *group) {
    Transaction *transaction = group->transactions;
    group->transactions = NULL;
    bool conflict = false;
    while (transaction != NULL) {
        Transaction *next = transaction->next;
        char statement[64];
        if (transaction->savepoint != 0) {
            snprintf(statement, sizeof statement, "RELEASE SAVEPOINT destrier_%d",
                     transaction->savepoint);
        } else {
            snprintf(statement, sizeof statement, "COMMIT");
        }
        // After a conflict the transaction can only be rolled back (a
        // COMMIT would roll it back without an error). So can a Postgres
        // transaction that a failed statement ended: its block let the
        // failure go, but its writes cannot be committed.
        const char *aborted = transaction->database->driver == DRIVER_POSTGRES
                                  ? postgres_aborted(transaction->connection)
                                  : NULL;
        char *error = atomic_conflict    ? copy_text("conflict")
                      : aborted != NULL ? copy_text(aborted)
                                        : driver_command(transaction->connection, statement);
        if (error != NULL && atomic_conflict) {
            // A savepoint of a transaction that failed: the outermost
            // group finds it at its own commit.
            free(error);
            if (transaction->savepoint == 0) {
                free(driver_command(transaction->connection, "ROLLBACK"));
                transaction_unlock(transaction);
                connection_give_back(transaction->database, transaction->connection, false);
            }
            conflict = true;
            free(transaction);
            transaction = next;
            continue;
        }
        if (error != NULL) {
            char *message = text_format("an atomic group could not commit its transaction on "
                                        "%s: %s",
                                        transaction->database->name, error);
            free(error);
            if (transaction->savepoint == 0) {
                free(driver_command(transaction->connection, "ROLLBACK"));
                transaction_unlock(transaction);
                connection_give_back(transaction->database, transaction->connection, true);
            }
            free(transaction);
            raise_panic(message);
        }
        if (transaction->savepoint == 0) {
            transaction_unlock(transaction);
            connection_give_back(transaction->database, transaction->connection, false);
        }
        free(transaction);
        transaction = next;
    }
    return conflict;
}

static void sql_group_abort(Group *group) {
    Transaction *transaction = group->transactions;
    group->transactions = NULL;
    while (transaction != NULL) {
        Transaction *next = transaction->next;
        if (transaction->savepoint != 0) {
            char statement[96];
            snprintf(statement, sizeof statement, "ROLLBACK TO SAVEPOINT destrier_%d",
                     transaction->savepoint);
            free(driver_command(transaction->connection, statement));
            snprintf(statement, sizeof statement, "RELEASE SAVEPOINT destrier_%d",
                     transaction->savepoint);
            free(driver_command(transaction->connection, statement));
        } else {
            char *error = driver_command(transaction->connection, "ROLLBACK");
            transaction_unlock(transaction);
            connection_give_back(transaction->database, transaction->connection, error != NULL);
            free(error);
        }
        free(transaction);
        transaction = next;
    }
}

// ----- Rows read together ----------------------------------------------------------
//
// The rows one query gives share a batch: the first time a program reads a
// reference (or a many-to-many relation) of any of them, the rows referred
// to are read for all of them at once, and kept here for the others. This is
// what keeps a program from running one query per row (N+1), whichever way
// it reaches the rows: a loop, `map`, a function, recursion.
//
// Generated code holds a batch in each row's `batch#` field, typed as a
// `String`: the object is laid out like an empty one (as a foreign handle
// is), and nothing but these functions reads past its length. Its slots hold
// Destrier objects, whose references the batch takes: slot 0 the query's
// `sql.Rows`, the others what each reference or relation read for them.

typedef struct RowBatchSlot {
    void *object;
    // A thread is reading for it, so that others do not read it too.
    bool loading;
} RowBatchSlot;

typedef struct RowBatch {
    Object header;
    int64_t length;
    pthread_mutex_t lock;
    // Signalled when a slot is put, for the threads waiting on it.
    pthread_cond_t put;
    // Grown when a slot past the end is claimed: a query comparing a
    // column with a row's value has a slot of its own, numbered across the
    // program.
    int64_t count;
    RowBatchSlot *slots;
} RowBatch;

static void drop_batch(Object *object) {
    RowBatch *batch = (RowBatch *)object;
    for (int64_t slot = 0; slot < batch->count; slot++) {
        destrier_release(batch->slots[slot].object);
    }
    free(batch->slots);
    pthread_mutex_destroy(&batch->lock);
    pthread_cond_destroy(&batch->put);
}

// Ints come as the words generated code holds (see small_value).
static int64_t batch_slot_of(int64_t word) {
    return is_small(word) ? word >> 1 : -1;
}

// A new batch of `count` slots (at least one), holding `rows` (whose
// reference it takes) in slot 0.
String *destrier_sql_batch_new(void *rows, int64_t count_word) {
    int64_t count = batch_slot_of(count_word);
    if (count < 1) {
        count = 1;
    }
    RowBatch *batch = destrier_allocate((int64_t)sizeof(RowBatch), drop_batch);
    batch->length = 0;
    pthread_mutex_init(&batch->lock, NULL);
    pthread_cond_init(&batch->put, NULL);
    batch->count = count;
    batch->slots = calloc((size_t)count, sizeof(RowBatchSlot));
    if (batch->slots == NULL) {
        out_of_memory();
    }
    batch->slots[0].object = rows;
    return (String *)batch;
}

// Makes room for `slot` (the lock held).
static void batch_reach(RowBatch *batch, int64_t slot) {
    if (slot < batch->count) {
        return;
    }
    int64_t count = slot + 1 > batch->count * 2 ? slot + 1 : batch->count * 2;
    RowBatchSlot *slots = realloc(batch->slots, (size_t)count * sizeof(RowBatchSlot));
    if (slots == NULL) {
        out_of_memory();
    }
    memset(slots + batch->count, 0, (size_t)(count - batch->count) * sizeof(RowBatchSlot));
    batch->slots = slots;
    batch->count = count;
}

// The object in `slot` (another reference), or NULL.
void *destrier_sql_batch_get(String *value, int64_t slot_word) {
    int64_t slot = batch_slot_of(slot_word);
    RowBatch *batch = (RowBatch *)value;
    if (batch == NULL || slot < 0) {
        return NULL;
    }
    pthread_mutex_lock(&batch->lock);
    void *found = slot < batch->count ? batch->slots[slot].object : NULL;
    destrier_retain(found);
    pthread_mutex_unlock(&batch->lock);
    return found;
}

// Whether the caller is to read what `slot` holds: true, marking the slot
// as read for, when it is empty and no other thread is reading for it. The
// caller then puts what it read, or NULL when reading failed. When another
// thread is reading for it, waits for that thread to put it (a second at
// most, after which the caller reads its own row alone), and gives false.
bool destrier_sql_batch_claim(String *value, int64_t slot_word) {
    int64_t slot = batch_slot_of(slot_word);
    RowBatch *batch = (RowBatch *)value;
    if (batch == NULL || slot < 0) {
        return false;
    }
    pthread_mutex_lock(&batch->lock);
    batch_reach(batch, slot);
    bool claimed = batch->slots[slot].object == NULL && !batch->slots[slot].loading;
    if (claimed) {
        batch->slots[slot].loading = true;
    } else if (batch->slots[slot].loading) {
        struct timespec until;
        clock_gettime(CLOCK_REALTIME, &until);
        until.tv_sec += 1;
        while (batch->slots[slot].loading) {
            if (pthread_cond_timedwait(&batch->put, &batch->lock, &until) != 0) {
                break;
            }
        }
    }
    pthread_mutex_unlock(&batch->lock);
    return claimed;
}

// Puts `object` (taking its reference; NULL to leave the slot empty) in
// `slot`, replacing what it held, and ends the caller's claim.
void destrier_sql_batch_put(String *value, int64_t slot_word, void *object) {
    int64_t slot = batch_slot_of(slot_word);
    RowBatch *batch = (RowBatch *)value;
    if (batch == NULL || slot < 0) {
        destrier_release(object);
        return;
    }
    pthread_mutex_lock(&batch->lock);
    batch_reach(batch, slot);
    void *old = batch->slots[slot].object;
    batch->slots[slot].object = object;
    batch->slots[slot].loading = false;
    pthread_cond_broadcast(&batch->put);
    pthread_mutex_unlock(&batch->lock);
    destrier_release(old);
}

// ----- Running a statement ----------------------------------------------------------

// Runs `statement` on the database `name`, which lives at `address`. On
// failure returns NULL and sets `*error`.
static List *migration_command(Database *database, const char *schema, const char *command,
                               List *parameters, const TypeInfo *info, String **error);
static List *migration_statement(Database *database, const char *tables, const char *statement,
                                 List *parameters, const TypeInfo *info, String **error);

List *destrier_sql_run(String *name, String *driver, String *address, String *schema,
                     String *tables, String *statement, List *parameters, const TypeInfo *info,
                     String **error) {
    Database *database = database_for(name->bytes, driver->bytes, address->bytes);
    if (strcmp(tables->bytes, "#migrate") == 0) {
        return migration_command(database, schema->bytes, statement->bytes, parameters, info,
                                 error);
    }
    // Opening the database when the program starts (`open#`, a database
    // with an indexed vector column): in the background, giving no rows at
    // once. A failure is the first statement's to give.
    if (strcmp(tables->bytes, "#open") == 0) {
        database_open_later(database, schema->bytes);
        Cells none = {0};
        return cells_list(&none, 0, 0, info);
    }
    // The statements of a migration's `data` block run in its transaction.
    if (schema->bytes[0] == '\x1d') {
        return migration_statement(database, tables->bytes, statement->bytes, parameters, info,
                                   error);
    }
    // The empty statement asks how often the tables were written.
    if (statement->length == 0) {
        Expected expected;
        expected_parse(&expected, tables->bytes);
        char number[32];
        snprintf(number, sizeof number, "%" PRId64, database_version(database, &expected));
        expected_free(&expected);
        Cells cells = {0};
        cells_add(&cells, tagged('i', number, strlen(number)));
        return cells_list(&cells, 1, 0, info);
    }
    // A value the program could not give (a vector of the wrong size):
    // its failure, before the database is asked.
    for (int64_t index = 0; parameters != NULL && index < parameters->length; index++) {
        String *value;
        memcpy(&value, parameters->data + (size_t)index * sizeof(String *), sizeof(String *));
        if (value->length > 0 && value->bytes[0] == 'e') {
            *error = string_from_c(value->bytes + 1);
            return NULL;
        }
    }
    bool grouped = current_group != NULL;
    Connection *connection = NULL;
    char *failure = grouped ? group_connection(database, schema->bytes, &connection)
                            : connection_take(database, schema->bytes, &connection);
    if (sql_log()) {
        fprintf(stderr, "sql %s: %s\n", name->bytes, statement->bytes);
    }
    if (failure != NULL) {
        *error = string_from_c(failure);
        free(failure);
        return NULL;
    }
    // Postgres ignores every statement of a transaction after one failed,
    // until it is rolled back: rather than a round trip that can only fail
    // with "current transaction is aborted", the statement fails at once
    // with the failure that ended the transaction.
    const char *aborted = grouped && database->driver == DRIVER_POSTGRES
                              ? postgres_aborted(connection)
                              : NULL;
    if (aborted != NULL) {
        *error = string_from_c(aborted);
        return NULL;
    }
    Expected expected;
    expected_parse(&expected, tables->bytes);
    Cells cells = {0};
    int64_t columns = 0;
    int64_t changed = 0;
    // A plain `SELECT` writes nothing a failure could take with it, and
    // rarely fails: it goes without the savepoint, which costs the server
    // about a tenth of a read-only handler's time. If one fails and the
    // block lets it go, the transaction is over: later statements fail with
    // that failure (above), and so does the commit, never silently.
    bool guard = grouped && database->driver == DRIVER_POSTGRES &&
                 strncasecmp(statement->bytes, "SELECT", 6) != 0;
    if (guard) {
        postgres_guard(connection, true);
    }
    failure = !grouped && database->driver == DRIVER_SQLITE
                  ? sqlite_execute_gated(connection, statement->bytes, parameters, &expected,
                                         &cells, &columns, &changed, database)
                  : driver_execute(connection, statement->bytes, parameters, &expected, &cells,
                                   &columns, &changed);
    if (guard) {
        postgres_guard(connection, false);
    }
    database_wrote(database, &expected);
    expected_free(&expected);
    if (!grouped) {
        connection_give_back(database, connection, connection->broken);
    }
    if (failure != NULL) {
        cells_free(&cells);
        *error = string_from_c(failure);
        free(failure);
        return NULL;
    }
    return cells_list(&cells, columns, changed, info);
}

// ----- SQLite ---------------------------------------------------------------------------

static char *sqlite_failure(sqlite3 *db) {
    return copy_text(sqlite3_errmsg(db));
}

// Each connection keeps the statements it prepared, so that a statement
// that runs again is only bound and stepped, not parsed and planned again.
// The key is the statement with the tables the compiler expects it to touch
// (the authorizer checks those as the statement is prepared). Up to
// STATEMENT_CACHE are kept; past that, the oldest kept is dropped.
#define STATEMENT_CACHE 64

typedef struct Prepared {
    uint64_t hash;
    // The statement, \x1f, the expected tables.
    char *key;
    sqlite3_stmt *statement;
    // The select after \x1d that gives the rows of an insert (see
    // `sqlite_execute_gated`), or NULL.
    sqlite3_stmt *then;
} Prepared;

typedef struct Sqlite {
    sqlite3 *db;
    Prepared prepared[STATEMENT_CACHE];
    size_t count;
    // The next to drop when all are taken.
    size_t oldest;
} Sqlite;

static uint64_t statement_hash(const char *statement, const char *tables) {
    uint64_t hash = 14695981039346656037ULL;
    for (const unsigned char *byte = (const unsigned char *)statement; *byte != '\0'; byte++) {
        hash = (hash ^ *byte) * 1099511628211ULL;
    }
    hash = (hash ^ 0x1f) * 1099511628211ULL;
    for (const unsigned char *byte = (const unsigned char *)tables; *byte != '\0'; byte++) {
        hash = (hash ^ *byte) * 1099511628211ULL;
    }
    return hash;
}

static bool statement_key_is(const char *key, const char *statement, const char *tables) {
    size_t length = strlen(statement);
    return strncmp(key, statement, length) == 0 && key[length] == '\x1f' &&
           strcmp(key + length + 1, tables) == 0;
}

static Prepared *prepared_find(Sqlite *sqlite, uint64_t hash, const char *statement,
                               const char *tables) {
    for (size_t index = 0; index < sqlite->count; index++) {
        Prepared *prepared = &sqlite->prepared[index];
        if (prepared->hash == hash && statement_key_is(prepared->key, statement, tables)) {
            return prepared;
        }
    }
    return NULL;
}

static void prepared_keep(Sqlite *sqlite, uint64_t hash, const char *statement,
                          const char *tables, sqlite3_stmt *prepared, sqlite3_stmt *then) {
    Prepared *slot;
    if (sqlite->count < STATEMENT_CACHE) {
        slot = &sqlite->prepared[sqlite->count++];
    } else {
        slot = &sqlite->prepared[sqlite->oldest];
        sqlite->oldest = (sqlite->oldest + 1) % STATEMENT_CACHE;
        sqlite3_finalize(slot->statement);
        sqlite3_finalize(slot->then);
        free(slot->key);
    }
    slot->hash = hash;
    slot->key = text_format("%s\x1f%s", statement, tables);
    slot->statement = prepared;
    slot->then = then;
}

// ----- Vectors -----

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

// The numbers of a vector's text, `[1,2.5,3]`, into `numbers` (of `*room`
// numbers, grown as needed): their count, or -1 when the text is not a
// vector.
static int64_t vector_numbers_in(const char *text, size_t length, double **numbers,
                                 size_t *room) {
    size_t at = 0;
    while (at < length && isspace((unsigned char)text[at])) {
        at++;
    }
    if (at >= length || text[at] != '[') {
        return -1;
    }
    at++;
    int64_t count = 0;
    for (;;) {
        while (at < length && isspace((unsigned char)text[at])) {
            at++;
        }
        if (at < length && text[at] == ']' && count == 0) {
            return 0;
        }
        size_t start = at;
        size_t used = 0;
        double number;
        bool read = vector_decimal(text + at, length - at, &used, &number);
        if (read) {
            at += used;
            while (at < length && isspace((unsigned char)text[at])) {
                at++;
            }
            read = at < length && (text[at] == ',' || text[at] == ']');
        }
        if (!read) {
            // Anything else `strtod` reads (`inf`, `0x1p3`, ...).
            at = start;
            while (at < length && text[at] != ',' && text[at] != ']') {
                at++;
            }
            char piece[64];
            if (at >= length || at == start || at - start >= sizeof piece) {
                return -1;
            }
            memcpy(piece, text + start, at - start);
            piece[at - start] = '\0';
            char *after;
            number = strtod(piece, &after);
            while (*after != '\0' && isspace((unsigned char)*after)) {
                after++;
            }
            if (after == piece || *after != '\0') {
                return -1;
            }
        }
        if ((size_t)count == *room) {
            size_t grown_room = *room == 0 ? 64 : *room * 2;
            double *grown = realloc(*numbers, grown_room * sizeof(double));
            if (grown == NULL) {
                return -1;
            }
            *numbers = grown;
            *room = grown_room;
        }
        (*numbers)[count++] = number;
        if (text[at++] == ']') {
            return count;
        }
    }
}

// As `vector_numbers_in`, into a new `*numbers` the caller frees.
static int64_t vector_numbers(const char *text, size_t length, double **numbers) {
    size_t room = 0;
    *numbers = NULL;
    return vector_numbers_in(text, length, numbers, &room);
}

// How a distance is measured: 'c' cosine, 'l' l2, 'i' the inner product.
static char vector_kind(const char *name) {
    if (name != NULL && strcmp(name, "l2") == 0) {
        return 'l';
    }
    if (name != NULL && strcmp(name, "inner_product") == 0) {
        return 'i';
    }
    return 'c';
}

// The distance between `a` and `b` (of `size` numbers each), as pgvector
// measures it (the inner product negated); NAN for the cosine distance of
// a vector of zeros, which has none. `norm_b`, when not negative, is
// |b|² worked out before.
static double vector_distance(const double *a, const double *b, int64_t size, char kind,
                              double norm_b) {
    if (kind == 'l') {
        double squares = 0;
        for (int64_t index = 0; index < size; index++) {
            double difference = a[index] - b[index];
            squares += difference * difference;
        }
        return sqrt(squares);
    }
    double dot = 0;
    if (kind == 'i') {
        for (int64_t index = 0; index < size; index++) {
            dot += a[index] * b[index];
        }
        return -dot;
    }
    double norm_a = 0;
    if (norm_b < 0) {
        norm_b = 0;
        for (int64_t index = 0; index < size; index++) {
            dot += a[index] * b[index];
            norm_a += a[index] * a[index];
            norm_b += b[index] * b[index];
        }
    } else {
        for (int64_t index = 0; index < size; index++) {
            dot += a[index] * b[index];
            norm_a += a[index] * a[index];
        }
    }
    if (norm_a == 0 || norm_b == 0) {
        return NAN;
    }
    return 1 - dot / (sqrt(norm_a) * sqrt(norm_b));
}

// A vector known for a whole statement (the one searched for), read once:
// SQLite keeps it with the statement (`sqlite3_set_auxdata`).
typedef struct KnownVector {
    int64_t size;  // -1: not a vector
    double norm;   // |v|²
    double numbers[];
} KnownVector;

static KnownVector *known_vector(const char *text, size_t length) {
    double *numbers = NULL;
    int64_t size = vector_numbers(text, length, &numbers);
    KnownVector *known =
        malloc(sizeof(KnownVector) + (size_t)(size > 0 ? size : 0) * sizeof(double));
    if (known == NULL) {
        free(numbers);
        return NULL;
    }
    known->size = size;
    known->norm = 0;
    for (int64_t index = 0; index < size; index++) {
        known->numbers[index] = numbers[index];
        known->norm += numbers[index] * numbers[index];
    }
    free(numbers);
    return known;
}

// `destrier_vector_distance(a, b, 'cosine' | 'l2' | 'inner_product')`, on
// SQLite: the distance between two vectors kept as text, as pgvector
// measures it (the inner product negated). The second vector, the one
// searched for, is read once per statement; the first, a row's, into a
// buffer each thread keeps.
static void sqlite_vector_distance(sqlite3_context *context, int count, sqlite3_value **values) {
    (void)count;
    if (sqlite3_value_type(values[0]) == SQLITE_NULL ||
        sqlite3_value_type(values[1]) == SQLITE_NULL) {
        sqlite3_result_null(context);
        return;
    }
    static _Thread_local double *row = NULL;
    static _Thread_local size_t row_room = 0;
    int64_t size_a = vector_numbers_in((const char *)sqlite3_value_text(values[0]),
                                       (size_t)sqlite3_value_bytes(values[0]), &row, &row_room);
    KnownVector *known = sqlite3_get_auxdata(context, 1);
    bool kept = known != NULL;
    if (known == NULL) {
        known = known_vector((const char *)sqlite3_value_text(values[1]),
                             (size_t)sqlite3_value_bytes(values[1]));
        if (known == NULL) {
            sqlite3_result_error_nomem(context);
            return;
        }
    }
    int64_t size_b = known->size;
    if (size_a < 0 || size_b < 0) {
        sqlite3_result_error(context, "a vector is written `[1,2.5,3]`", -1);
    } else if (size_a != size_b) {
        char message[96];
        snprintf(message, sizeof message, "vectors of %" PRId64 " and %" PRId64 " dimensions",
                 size_a, size_b);
        sqlite3_result_error(context, message, -1);
    } else {
        double distance = vector_distance(row, known->numbers, size_a,
                                          vector_kind((const char *)sqlite3_value_text(values[2])),
                                          known->norm);
        if (isnan(distance)) {
            sqlite3_result_null(context);
        } else {
            sqlite3_result_double(context, distance);
        }
    }
    if (!kept) {
        // Kept with the statement when the value stays for it (a bound
        // vector); freed at once otherwise.
        sqlite3_set_auxdata(context, 1, known, free);
    }
}

static size_t split_in_place(char *text, char separator, char ***parts);

#include "vectors.c"

// `lower(text)` and `upper(text)` change the case of the letters `lowercase`
// and `uppercase` change (runtime.c), not only ASCII ones as SQLite's own do:
// `User.name.icontains(text)` then finds the same rows as on Postgres, whose
// `lower` knows accented letters too. `LIKE` is made case-sensitive, as on
// Postgres, so that `contains` is the same on both.
static void sqlite_case(sqlite3_context *context, int count, sqlite3_value **values) {
    (void)count;
    if (sqlite3_value_type(values[0]) == SQLITE_NULL) {
        sqlite3_result_null(context);
        return;
    }
    const unsigned char *bytes = sqlite3_value_text(values[0]);
    int64_t length = sqlite3_value_bytes(values[0]);
    if (bytes == NULL) {
        sqlite3_result_error_nomem(context);
        return;
    }
    bool upper = sqlite3_user_data(context) != NULL;
    // As in `destrier_string_case`, twice the length is always enough.
    char *buffer = malloc((size_t)length * 2 + 1);
    if (buffer == NULL) {
        sqlite3_result_error_nomem(context);
        return;
    }
    int64_t written = 0;
    int64_t index = 0;
    while (index < length) {
        int64_t size;
        uint32_t code = decode_character((const char *)bytes + index, length - index, &size);
        written += encode_character(change_case(code, upper), buffer + written);
        index += size;
    }
    sqlite3_result_text(context, buffer, (int)written, free);
}

static char *sqlite_open(Database *database, sqlite3 **out) {
    sqlite3 *db = NULL;
    int flags = SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE | SQLITE_OPEN_NOMUTEX;
    // `:memory:` is one database per program, which every connection
    // opens by its name in SQLite's `memdb`.
    char *memory = database->memory ? text_format("/destrier-%ld-%p", (long)getpid(), (void *)database)
                                    : NULL;
    int opened = memory != NULL ? sqlite3_open_v2(memory, &db, flags, "memdb")
                                : sqlite3_open_v2(database->address, &db, flags, NULL);
    free(memory);
    if (opened != SQLITE_OK) {
        char *message = text_format("cannot open %s: %s", database->address,
                                    db != NULL ? sqlite3_errmsg(db) : "out of memory");
        sqlite3_close_v2(db);
        return message;
    }
    sqlite3_busy_timeout(db, 30000);
    const char *setup = database->memory ? "PRAGMA foreign_keys = ON; PRAGMA case_sensitive_like = ON"
                                         : "PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON; "
                                           "PRAGMA case_sensitive_like = ON";
    char *error = NULL;
    if (sqlite3_exec(db, setup, NULL, NULL, &error) != SQLITE_OK) {
        char *message = text_format("cannot set up %s: %s", database->address,
                                    error != NULL ? error : sqlite3_errmsg(db));
        sqlite3_free(error);
        sqlite3_close_v2(db);
        return message;
    }
    static char upper_flag = 1;
    int flags_case = SQLITE_UTF8 | SQLITE_DETERMINISTIC | SQLITE_INNOCUOUS;
    sqlite3_create_function_v2(db, "lower", 1, flags_case, NULL, sqlite_case, NULL, NULL, NULL);
    sqlite3_create_function_v2(db, "upper", 1, flags_case, &upper_flag, sqlite_case, NULL, NULL,
                               NULL);
    sqlite3_create_function_v2(db, "destrier_vector_distance", 3, flags_case, NULL,
                               sqlite_vector_distance, NULL, NULL, NULL);
    *out = db;
    return NULL;
}

static char *sqlite_connect(Database *database, Connection *connection) {
    if (database->memory) {
        // The first connection opens the anchor too (`database->lock` is
        // held while the schema is not ready, which is the case then).
        pthread_mutex_lock(&databases_lock);
        if (database->anchor == NULL) {
            sqlite3 *anchor = NULL;
            char *error = sqlite_open(database, &anchor);
            if (error != NULL) {
                pthread_mutex_unlock(&databases_lock);
                return error;
            }
            database->anchor = anchor;
        }
        pthread_mutex_unlock(&databases_lock);
    }
    sqlite3 *db = NULL;
    char *error = sqlite_open(database, &db);
    if (error != NULL) {
        return error;
    }
    Sqlite *sqlite = allocate_bytes(sizeof(Sqlite));
    memset(sqlite, 0, sizeof(Sqlite));
    sqlite->db = db;
    connection->handle = sqlite;
    return NULL;
}

static void sqlite_disconnect(Connection *connection) {
    Sqlite *sqlite = connection->handle;
    for (size_t index = 0; index < sqlite->count; index++) {
        sqlite3_finalize(sqlite->prepared[index].statement);
        sqlite3_finalize(sqlite->prepared[index].then);
        free(sqlite->prepared[index].key);
    }
    sqlite3_close_v2(sqlite->db);
    free(sqlite);
}

static int sqlite_authorize(void *argument, int action, const char *first, const char *second,
                            const char *database, const char *trigger) {
    (void)second;
    (void)database;
    (void)trigger;
    Expected *expected = argument;
    // SQLite's own tables, the vector indexes' changes (vectors.c) and
    // `json_each`, which gives a search the rows its graph proposes.
    if (first == NULL || strncmp(first, "sqlite_", 7) == 0 ||
        strncmp(first, "dst_vector_", 11) == 0 || strcmp(first, "json_each") == 0) {
        return SQLITE_OK;
    }
    switch (action) {
    case SQLITE_READ:
        return expected_allows(expected, first, false) ? SQLITE_OK : SQLITE_DENY;
    case SQLITE_INSERT:
    case SQLITE_UPDATE:
    case SQLITE_DELETE:
        return expected_allows(expected, first, true) ? SQLITE_OK : SQLITE_DENY;
    default:
        return SQLITE_OK;
    }
}

static char *sqlite_bind(sqlite3 *db, sqlite3_stmt *prepared, List *parameters) {
    int count = sqlite3_bind_parameter_count(prepared);
    for (int index = 1; index <= count; index++) {
        const char *name = sqlite3_bind_parameter_name(prepared, index);
        if (name != NULL && strcmp(name, ":dst_nearest") == 0) {
            const char *ids = sqlite_nearest != NULL ? sqlite_nearest : "[]";
            if (sqlite3_bind_text(prepared, index, ids, -1, SQLITE_TRANSIENT) != SQLITE_OK) {
                return sqlite_failure(db);
            }
            continue;
        }
        long number = name != NULL && name[0] == '$' ? strtol(name + 1, NULL, 10) : 0;
        if (parameters == NULL || number < 1 || number > parameters->length) {
            return text_format("the statement has a parameter %s with no value",
                               name != NULL ? name : "?");
        }
        String *value;
        memcpy(&value, parameters->data + (number - 1) * sizeof(String *), sizeof(String *));
        const char *body = value->bytes + 1;
        int result = SQLITE_OK;
        switch (value->bytes[0]) {
        case 'i': {
            errno = 0;
            long long integer = strtoll(body, NULL, 10);
            if (errno == ERANGE) {
                return text_format("the Int %s does not fit in a 64-bit database integer", body);
            }
            result = sqlite3_bind_int64(prepared, index, integer);
            break;
        }
        case 'r':
            result = sqlite3_bind_double(prepared, index, strtod(body, NULL));
            break;
        case 'b':
            result = sqlite3_bind_int64(prepared, index, body[0] == '1');
            break;
        case 't':
        case 'd':  // a date, `YYYY-MM-DD`
        case 's':  // an instant, UTC `YYYY-MM-DD HH:MM:SS.ffffff`
        case 'u':  // a UUID, lowercase text (spec item 147)
        case 'v':  // a vector, `[1,2.5,3]`
            result = sqlite3_bind_text(prepared, index, body, (int)(value->length - 1),
                                       SQLITE_TRANSIENT);
            break;
        default:
            result = sqlite3_bind_null(prepared, index);
            break;
        }
        if (result != SQLITE_OK) {
            return sqlite_failure(db);
        }
    }
    return NULL;
}

// Steps a bound statement, adding its rows to `cells`.
static int sqlite_rows(sqlite3_stmt *prepared, Cells *cells, int64_t *columns) {
    int result;
    *columns = sqlite3_column_count(prepared);
    char number[64];
    while ((result = sqlite3_step(prepared)) == SQLITE_ROW) {
        for (int column = 0; column < *columns; column++) {
            switch (sqlite3_column_type(prepared, column)) {
            case SQLITE_INTEGER: {
                size_t length = integer_text(sqlite3_column_int64(prepared, column), number);
                cells_add(cells, tagged('i', number, length));
                break;
            }
            case SQLITE_FLOAT:
                // The shortest text that reads back as the same number.
                float_text(sqlite3_column_double(prepared, column), number);
                cells_add(cells, tagged_c('r', number));
                break;
            case SQLITE_NULL:
                cells_add(cells, tagged('n', "", 0));
                break;
            default: {
                const unsigned char *bytes = sqlite3_column_text(prepared, column);
                int length = sqlite3_column_bytes(prepared, column);
                cells_add(cells, tagged('t', (const char *)bytes, (size_t)length));
                break;
            }
            }
        }
    }
    return result;
}

// Prepares `statement` (its first `bytes`, or all of it for -1) under the
// expected tables' authorizer.
static char *sqlite_prepare(sqlite3 *db, const char *statement, int bytes, Expected *expected,
                            Database *gate, sqlite3_stmt **prepared) {
    const char *tail = NULL;
    if (expected != NULL) {
        sqlite3_set_authorizer(db, sqlite_authorize, expected);
    }
    // Preparing reads the schema, which on `:memory:` waits for a
    // writer like any read.
    bool reading = gate != NULL && gate->memory;
    if (reading) {
        reader_take(gate);
    }
    int result = sqlite3_prepare_v2(db, statement, bytes, prepared, &tail);
    if (reading) {
        reader_give_back(gate);
    }
    if (expected != NULL) {
        sqlite3_set_authorizer(db, NULL, NULL);
    }
    if (result != SQLITE_OK) {
        *prepared = NULL;
        if (expected != NULL && expected->unexpected != NULL) {
            return unexpected_message(expected);
        }
        return sqlite_failure(db);
    }
    return NULL;
}

// ----- SQLite: vector indexes (vectors.c) --------------------------------------------
//
// SQLite records the changes of an indexed vector column itself: triggers
// on the table add the row's id to `dst_vector_changes`, numbered in the
// order of the writes (made at start-up, like derived indexes, and not
// part of the schema compared). A search reads the changes after the last
// one the graph took in, and the rows they name. The last 100,000 changes
// are kept; a program that missed more builds its graph again.
//
// Inside a transaction the graph is not changed (the transaction may yet
// be undone): the rows changed since the graph's last change, the
// transaction's own included, are added to those the graph proposes.

#define SQLITE_VECTOR_CHANGES_KEPT 100000
// The first and last changes recorded (each read from the key's ends: one
// query asking for both would read every change).
#define SQLITE_VECTOR_BOUNDS                                                         \
    "SELECT (SELECT min(\"seq\") FROM \"dst_vector_changes\"), (SELECT max(\"seq\") FROM " \
    "\"dst_vector_changes\")"

// The statements that make the changes table and an indexed column's
// triggers, when missing.
static char *sqlite_vector_setup(const VectorIndex *index) {
    char word = index->kind;
    return text_format(
        "CREATE TABLE IF NOT EXISTS \"dst_vector_changes\" (\"seq\" INTEGER PRIMARY KEY "
        "AUTOINCREMENT, \"tbl\" TEXT NOT NULL, \"row\" INTEGER NOT NULL);\n"
        "CREATE TRIGGER IF NOT EXISTS \"dst_vector_changes_kept\" AFTER INSERT ON "
        "\"dst_vector_changes\" BEGIN DELETE FROM \"dst_vector_changes\" WHERE \"seq\" <= "
        "new.\"seq\" - %d; END;\n"
        "CREATE TRIGGER IF NOT EXISTS \"dst_vector_%s_%s_%c_insert\" AFTER INSERT ON \"%s\" "
        "BEGIN INSERT INTO \"dst_vector_changes\" (\"tbl\", \"row\") VALUES ('%s', new.rowid); "
        "END;\n"
        "CREATE TRIGGER IF NOT EXISTS \"dst_vector_%s_%s_%c_update\" AFTER UPDATE ON \"%s\" "
        "WHEN new.rowid IS NOT old.rowid OR new.\"%s\" IS NOT old.\"%s\" "
        "BEGIN INSERT INTO \"dst_vector_changes\" (\"tbl\", \"row\") VALUES ('%s', old.rowid), "
        "('%s', new.rowid); END;\n"
        "CREATE TRIGGER IF NOT EXISTS \"dst_vector_%s_%s_%c_delete\" AFTER DELETE ON \"%s\" "
        "BEGIN INSERT INTO \"dst_vector_changes\" (\"tbl\", \"row\") VALUES ('%s', old.rowid); "
        "END;",
        SQLITE_VECTOR_CHANGES_KEPT, index->table, index->column, word, index->table,
        index->table, index->table, index->column, word, index->table, index->column,
        index->column, index->table, index->table, index->table, index->column, word,
        index->table, index->table);
}

// Runs one query of the runtime's own: the statement's rows, one call of
// `row` each. On `:memory:` outside a group it takes its turn to read.
static char *sqlite_vector_query(sqlite3 *db, Database *gate, const char *text, int64_t number,
                                 void (*row)(sqlite3_stmt *, void *), void *argument) {
    bool reading = gate != NULL && gate->memory;
    if (reading) {
        reader_take(gate);
    }
    sqlite3_stmt *prepared = NULL;
    char *error = NULL;
    if (sqlite3_prepare_v2(db, text, -1, &prepared, NULL) != SQLITE_OK) {
        error = sqlite_failure(db);
    } else {
        if (sqlite3_bind_parameter_count(prepared) > 0) {
            sqlite3_bind_int64(prepared, 1, number);
        }
        int result;
        while ((result = sqlite3_step(prepared)) == SQLITE_ROW) {
            row(prepared, argument);
        }
        if (result != SQLITE_DONE) {
            error = sqlite_failure(db);
        }
    }
    sqlite3_finalize(prepared);
    if (reading) {
        reader_give_back(gate);
    }
    return error;
}

typedef struct SqliteChanges {
    int64_t low;
    int64_t high;
    bool any;
    // The rows changed, with their vectors (NULL: none) when read.
    int64_t *ids;
    char **vectors;
    size_t count;
} SqliteChanges;

static void sqlite_changes_bounds(sqlite3_stmt *prepared, void *argument) {
    SqliteChanges *changes = argument;
    changes->any = sqlite3_column_type(prepared, 0) != SQLITE_NULL;
    changes->low = sqlite3_column_int64(prepared, 0);
    changes->high = sqlite3_column_int64(prepared, 1);
}

static void sqlite_changes_row(sqlite3_stmt *prepared, void *argument) {
    SqliteChanges *changes = argument;
    changes->ids = realloc(changes->ids, (changes->count + 1) * sizeof(int64_t));
    changes->vectors = realloc(changes->vectors, (changes->count + 1) * sizeof(char *));
    if (changes->ids == NULL || changes->vectors == NULL) {
        out_of_memory();
    }
    changes->ids[changes->count] = sqlite3_column_int64(prepared, 0);
    changes->vectors[changes->count] =
        sqlite3_column_count(prepared) > 1 && sqlite3_column_type(prepared, 1) != SQLITE_NULL
            ? copy_text((const char *)sqlite3_column_text(prepared, 1))
            : NULL;
    changes->count++;
}

static void sqlite_changes_free(SqliteChanges *changes) {
    for (size_t index = 0; index < changes->count; index++) {
        free(changes->vectors[index]);
    }
    free(changes->ids);
    free(changes->vectors);
    memset(changes, 0, sizeof(SqliteChanges));
}

// Builds the graph from every row, then takes in the changes made since.
static char *sqlite_vector_build(sqlite3 *db, Database *gate, VectorIndex *index) {
    SqliteChanges bounds = {0};
    char *error = sqlite_vector_query(
        db, gate, SQLITE_VECTOR_BOUNDS, 0,
        sqlite_changes_bounds, &bounds);
    if (error != NULL) {
        return error;
    }
    SqliteChanges rows = {0};
    char *text = text_format("SELECT rowid, \"%s\" FROM \"%s\"", index->column, index->table);
    error = sqlite_vector_query(db, gate, text, 0, sqlite_changes_row, &rows);
    free(text);
    if (error != NULL) {
        sqlite_changes_free(&rows);
        return error;
    }
    Hnsw graph;
    hnsw_init(&graph, index->kind);
    for (size_t at = 0; at < rows.count; at++) {
        const char *vector = rows.vectors[at];
        vector_index_take(&graph, rows.ids[at], vector, vector != NULL ? strlen(vector) : 0);
    }
    sqlite_changes_free(&rows);
    pthread_rwlock_wrlock(&index->lock);
    hnsw_free(&index->graph);
    index->graph = graph;
    index->built = true;
    index->seen = bounds.any ? bounds.high : 0;
    pthread_rwlock_unlock(&index->lock);
    return NULL;
}

// Brings the graph up to date with the changes the database recorded. A
// graph not built yet, or no longer up to date, is built in the background
// (`vector_index_build_later`) and the search reads every row meanwhile, as
// when there are more than `VECTOR_SYNC_INLINE` changes to take in; a graph
// with many deleted nodes keeps serving while its successor is built.
static char *sqlite_vector_sync(sqlite3 *db, Database *database, Database *gate,
                                VectorIndex *index, bool background) {
    pthread_rwlock_rdlock(&index->lock);
    bool built = index->built;
    bool worn = vector_index_worn(index);
    int64_t seen = index->seen;
    pthread_rwlock_unlock(&index->lock);
    if (!built) {
        vector_index_build_later(database, index);
        return copy_text("the index is being built");
    }
    if (worn) {
        vector_index_build_later(database, index);
    }
    SqliteChanges bounds = {0};
    char *error = sqlite_vector_query(
        db, gate, SQLITE_VECTOR_BOUNDS, 0,
        sqlite_changes_bounds, &bounds);
    if (error != NULL || !bounds.any || bounds.high <= seen) {
        return error;
    }
    if (!background && bounds.high - seen > VECTOR_SYNC_INLINE) {
        // Many changes (rows loaded in bulk): taken in in the background.
        vector_index_build_later(database, index);
        return copy_text("the index is taking in many changes");
    }
    if (bounds.low > seen + 1) {
        // Changes were let go of before this program read them.
        pthread_rwlock_wrlock(&index->lock);
        if (index->seen == seen) {
            index->built = false;
        }
        pthread_rwlock_unlock(&index->lock);
        vector_index_build_later(database, index);
        return copy_text("the index is being built");
    }
    SqliteChanges changes = {0};
    char *text = text_format(
        "SELECT c.\"row\", t.\"%s\" FROM \"dst_vector_changes\" AS c LEFT JOIN \"%s\" AS t ON "
        "t.rowid = c.\"row\" WHERE c.\"seq\" > ?1 AND c.\"seq\" <= %" PRId64
        " AND c.\"tbl\" = '%s' ORDER BY c.\"seq\"",
        index->column, index->table, bounds.high, index->table);
    error = sqlite_vector_query(db, gate, text, seen, sqlite_changes_row, &changes);
    free(text);
    if (error == NULL) {
        pthread_rwlock_wrlock(&index->lock);
        // Another search may have taken in these changes (or later ones).
        if (index->seen < bounds.high) {
            for (size_t at = 0; at < changes.count; at++) {
                const char *vector = changes.vectors[at];
                vector_index_take(&index->graph, changes.ids[at], vector,
                                  vector != NULL ? strlen(vector) : 0);
            }
            index->seen = bounds.high;
        }
        pthread_rwlock_unlock(&index->lock);
    }
    sqlite_changes_free(&changes);
    return error;
}

static char *sqlite_execute_gated(Connection *connection, const char *statement,
                                  List *parameters, Expected *expected, Cells *cells,
                                  int64_t *columns, int64_t *changed, Database *gate);

typedef struct SqliteRun {
    Connection *connection;
    List *parameters;
    Expected *expected;
    Database *gate;
} SqliteRun;

// Runs the narrowed statement, the rows proposed bound as a JSON array.
static char *sqlite_vector_run(void *context, const char *narrowed, Cells *cells,
                               int64_t *columns, int64_t *changed) {
    SqliteRun *run = context;
    Text list = {0};
    text_add_c(&list, "[");
    char number[32];
    for (size_t at = 0; at < vector_nearest_count; at++) {
        if (at > 0) {
            text_add_c(&list, ",");
        }
        integer_text(vector_nearest[at], number);
        text_add_c(&list, number);
    }
    text_add_c(&list, "]");
    sqlite_nearest = list.bytes;
    char *failure = sqlite_execute_gated(run->connection, narrowed, run->parameters,
                                         run->expected, cells, columns, changed, run->gate);
    sqlite_nearest = NULL;
    free(list.bytes);
    return failure;
}

// A search by an indexed vector column (`search`, read from `statement`):
// the statement run on the rows the graph proposes. False when the index
// cannot serve it (then the statement runs as it is).
static bool sqlite_vector_search(Connection *connection, const char *statement,
                                 const VectorSearch *search, VectorIndex *index,
                                 List *parameters, Expected *expected, Cells *cells,
                                 int64_t *columns, int64_t *changed, Database *gate,
                                 char **failure) {
    Sqlite *sqlite = connection->handle;
    sqlite3 *db = sqlite->db;
    double *numbers = NULL;
    int64_t dims = 0;
    if (!vector_search_query(search, parameters, &numbers, &dims)) {
        return false;
    }
    // Outside a transaction, the graph takes in the changes; inside one, the
    // rows changed since it last did are added to those it proposes.
    SqliteChanges extra = {0};
    if (sqlite3_get_autocommit(db)) {
        char *error = sqlite_vector_sync(db, connection->database, gate, index, false);
        if (error != NULL) {
            if (sql_log()) {
                fprintf(stderr, "sql %s: the vector index of %s.%s is not used: %s\n",
                        connection->database->name, index->table, index->column, error);
            }
            free(error);
            return false;
        }
    } else {
        pthread_rwlock_rdlock(&index->lock);
        bool built = index->built;
        int64_t seen = index->seen;
        pthread_rwlock_unlock(&index->lock);
        if (!built) {
            vector_index_build_later(connection->database, index);
            return false;
        }
        char *error = sqlite_vector_query(
            db, NULL, "SELECT \"row\" FROM \"dst_vector_changes\" WHERE \"seq\" > ?1", seen,
            sqlite_changes_row, &extra);
        if (error != NULL) {
            free(error);
            sqlite_changes_free(&extra);
            return false;
        }
    }
    char *condition = text_format("%srowid IN (SELECT value FROM json_each(:dst_nearest))",
                                  search->qualifier);
    char *narrowed = vector_search_narrowed(statement, search, condition);
    free(condition);
    SqliteRun run = {connection, parameters, expected, gate};
    bool served = vector_search_run(connection->database, index, search, numbers, dims, extra.ids,
                                    extra.count, narrowed, sqlite_vector_run, &run, cells,
                                    columns, changed, failure);
    free(narrowed);
    sqlite_changes_free(&extra);
    return served;
}

// Runs a statement. `gate`, for a statement outside any atomic group, is
// its database: the statement then takes its turn to write if it writes
// (`writer_take`), or to read on a `:memory:` database (`reader_take`),
// for as long as it runs.
//
// An insert of one row gives its row back through a select after \x1d,
// run right after it on this connection in the same turn, rather than
// through `RETURNING` (see `insert_returning` in src/sql/backend/sqlite.rs).
static char *sqlite_execute_gated(Connection *connection, const char *statement,
                                  List *parameters, Expected *expected, Cells *cells,
                                  int64_t *columns, int64_t *changed, Database *gate) {
    Sqlite *sqlite = connection->handle;
    sqlite3 *db = sqlite->db;
    // A search by an indexed vector column, on the rows its graph proposes.
    Database *database = connection->database;
    if (expected != NULL && sqlite_nearest == NULL && database != NULL &&
        database->vectors != NULL && strstr(statement, "destrier_vector_distance(") != NULL) {
        VectorSearch search;
        VectorIndex *index = NULL;
        if (vector_search_read(statement, &search)) {
            index = vector_index_find(database->vectors, search.table, search.column, search.kind);
        }
        char *failure = NULL;
        if (index != NULL && sqlite_vector_search(connection, statement, &search, index,
                                                  parameters, expected, cells, columns, changed,
                                                  gate, &failure)) {
            return failure;
        }
    }
    sqlite3_stmt *prepared = NULL;
    sqlite3_stmt *then = NULL;
    // Statements the compiler wrote are kept prepared; plain commands
    // (`BEGIN`, `SAVEPOINT destrier_12`, migrations) are not.
    bool keep = expected != NULL;
    uint64_t hash = 0;
    if (keep) {
        hash = statement_hash(statement, expected->text);
        Prepared *found = prepared_find(sqlite, hash, statement, expected->text);
        if (found != NULL) {
            prepared = found->statement;
            then = found->then;
        }
    }
    if (prepared == NULL) {
        const char *after = strchr(statement, '\x1d');
        int bytes = after != NULL ? (int)(after - statement) : -1;
        char *failure = sqlite_prepare(db, statement, bytes, expected, gate, &prepared);
        if (failure == NULL && after != NULL) {
            failure = sqlite_prepare(db, after + 1, -1, expected, gate, &then);
        }
        if (failure != NULL) {
            sqlite3_finalize(prepared);
            sqlite3_finalize(then);
            return failure;
        }
        if (prepared == NULL) {
            sqlite3_finalize(then);
            return NULL;  // nothing but space or comments
        }
        if (keep) {
            prepared_keep(sqlite, hash, statement, expected->text, prepared, then);
        }
    }
    bool writer = false;
    bool reader = false;
    if (gate != NULL) {
        writer = !sqlite3_stmt_readonly(prepared);
        reader = !writer && gate->memory;
        if (writer) {
            writer_take(gate);
        } else if (reader) {
            reader_take(gate);
        }
    }
    char *error = sqlite_bind(db, prepared, parameters);
    if (error == NULL) {
        int result = sqlite_rows(prepared, cells, columns);
        if (result != SQLITE_DONE) {
            error = sqlite_failure(db);
        } else {
            *changed = sqlite3_changes64(db);
            if (then != NULL && sqlite_rows(then, cells, columns) != SQLITE_DONE) {
                error = sqlite_failure(db);
            }
        }
    }
    // A kept statement is reset (which also ends the read it was doing);
    // the others are done with.
    if (keep) {
        sqlite3_reset(prepared);
        if (then != NULL) {
            sqlite3_reset(then);
        }
    } else {
        sqlite3_finalize(prepared);
        sqlite3_finalize(then);
    }
    if (writer) {
        writer_give_back(gate);
    } else if (reader) {
        reader_give_back(gate);
    }
    return error;
}

static char *sqlite_execute(Connection *connection, const char *statement, List *parameters,
                            Expected *expected, Cells *cells, int64_t *columns,
                            int64_t *changed) {
    return sqlite_execute_gated(connection, statement, parameters, expected, cells, columns,
                                changed, NULL);
}

// The schema: one section per kind of database, separated by \x1e; in each,
// the statements that create the database, separated by \x1f. SQLite keeps
// the text of each in `sqlite_master`, so an existing database matches the
// schema when it holds each of them exactly, and no other trigger on the
// schema's tables.
static char *schema_section(const char *schema, int wanted) {
    const char *start = schema;
    for (int section = 0; section < wanted; section++) {
        start = strchr(start, '\x1e');
        if (start == NULL) {
            return copy_text("");
        }
        start++;
    }
    const char *end = strchr(start, '\x1e');
    size_t length = end != NULL ? (size_t)(end - start) : strlen(start);
    char *section = allocate_bytes(length + 1);
    memcpy(section, start, length);
    section[length] = '\0';
    return section;
}

// Splits `text` at each `separator`, in place.
static size_t split_in_place(char *text, char separator, char ***parts) {
    size_t count = 0;
    *parts = NULL;
    if (*text == '\0') {
        return 0;
    }
    char *cursor = text;
    for (;;) {
        *parts = realloc(*parts, (count + 1) * sizeof(char *));
        if (*parts == NULL) {
            out_of_memory();
        }
        (*parts)[count++] = cursor;
        char *next = strchr(cursor, separator);
        if (next == NULL) {
            break;
        }
        *next = '\0';
        cursor = next + 1;
    }
    return count;
}

typedef struct MasterRow {
    char *type;
    char *name;
    char *table;
    char *sql;
} MasterRow;

typedef struct Master {
    MasterRow *rows;
    size_t count;
} Master;

static int master_row(void *argument, int count, char **values, char **names) {
    (void)names;
    Master *master = argument;
    if (count < 4) {
        return 0;
    }
    master->rows = realloc(master->rows, (master->count + 1) * sizeof(MasterRow));
    if (master->rows == NULL) {
        out_of_memory();
    }
    MasterRow *row = &master->rows[master->count++];
    row->type = copy_text(values[0] != NULL ? values[0] : "");
    row->name = copy_text(values[1] != NULL ? values[1] : "");
    row->table = copy_text(values[2] != NULL ? values[2] : "");
    row->sql = copy_text(values[3] != NULL ? values[3] : "");
    return 0;
}

static void master_free(Master *master) {
    for (size_t index = 0; index < master->count; index++) {
        free(master->rows[index].type);
        free(master->rows[index].name);
        free(master->rows[index].table);
        free(master->rows[index].sql);
    }
    free(master->rows);
}

// Creates the database from the schema, all or nothing, with the statements
// `also` (separated by \x1f) in the same transaction.
static char *sqlite_create(Connection *connection, const char *schema, const char *name,
                           const char *also) {
    sqlite3 *db = ((Sqlite *)connection->handle)->db;
    char *section = schema_section(schema, 0);
    char **statements = NULL;
    size_t count = split_in_place(section, '\x1f', &statements);
    Text script = {0};
    text_add_c(&script, "BEGIN IMMEDIATE;\n");
    for (size_t index = 0; index < count; index++) {
        text_add_c(&script, statements[index]);
        text_add_c(&script, ";\n");
    }
    if (also != NULL) {
        text_add_c(&script, also);
    }
    text_add_c(&script, "COMMIT;");
    char *error = NULL;
    char *failure = NULL;
    if (sqlite3_exec(db, script.bytes, NULL, NULL, &error) != SQLITE_OK) {
        failure = text_format("cannot create the tables of %s: %s", name,
                              error != NULL ? error : sqlite3_errmsg(db));
        sqlite3_free(error);
        sqlite3_exec(db, "ROLLBACK", NULL, NULL, NULL);
    }
    free(script.bytes);
    free(statements);
    free(section);
    return failure;
}

// Compares the database with the schema. `*empty` tells whether it holds
// nothing at all, which leaves it to be created.
static char *sqlite_compare(Connection *connection, const char *schema, const char *name,
                            bool *empty) {
    sqlite3 *db = ((Sqlite *)connection->handle)->db;
    Master master = {0};
    char *error = NULL;
    *empty = false;
    if (sqlite3_exec(db,
                     "SELECT type, name, tbl_name, sql FROM sqlite_master "
                     "WHERE name NOT LIKE 'sqlite_%'",
                     master_row, &master, &error) != SQLITE_OK) {
        char *message = text_format("cannot read the schema of %s: %s", name,
                                    error != NULL ? error : sqlite3_errmsg(db));
        sqlite3_free(error);
        master_free(&master);
        return message;
    }
    if (master.count == 0) {
        *empty = true;
        master_free(&master);
        return NULL;
    }
    char *section = schema_section(schema, 0);
    char **statements = NULL;
    size_t count = split_in_place(section, '\x1f', &statements);
    char *failure = NULL;
    // Every declared table, view and trigger, exactly as declared.
    char **tables = allocate_bytes((count + 1) * sizeof(char *));
    size_t table_count = 0;
    for (size_t index = 0; index < count && failure == NULL; index++) {
        bool found = false;
        for (size_t row = 0; row < master.count; row++) {
            if (strcmp(master.rows[row].sql, statements[index]) == 0) {
                found = true;
                if (strcmp(master.rows[row].type, "table") == 0) {
                    tables[table_count++] = master.rows[row].name;
                }
                break;
            }
        }
        if (!found) {
            failure = text_format(
                "the database does not match the schema declared for %s: it has no %s", name,
                statements[index]);
        }
    }
    // No trigger of its own on the declared tables.
    for (size_t row = 0; row < master.count && failure == NULL; row++) {
        // The triggers recording a vector index's changes are the runtime's.
        if (strcmp(master.rows[row].type, "trigger") != 0 ||
            strncmp(master.rows[row].name, "dst_vector_", 11) == 0) {
            continue;
        }
        bool declared = false;
        for (size_t index = 0; index < count; index++) {
            if (strcmp(master.rows[row].sql, statements[index]) == 0) {
                declared = true;
            }
        }
        bool on_declared_table = false;
        for (size_t index = 0; index < table_count; index++) {
            if (strcasecmp(master.rows[row].table, tables[index]) == 0) {
                on_declared_table = true;
            }
        }
        if (!declared && on_declared_table) {
            failure = text_format("the database does not match the schema declared for %s: "
                                  "it has a trigger %s on table %s that the schema does "
                                  "not declare",
                                  name, master.rows[row].name, master.rows[row].table);
        }
    }
    free(tables);
    free(statements);
    free(section);
    master_free(&master);
    return failure;
}


// ----- Postgres -------------------------------------------------------------------------
//
// The frontend/backend protocol, version 3: sign-in (cleartext, MD5 or
// SCRAM-SHA-256), then each statement as Parse, Bind, Describe, Execute and
// Sync, with every value as text. TLS and hashes come from tls.c.

typedef struct DestrierTls DestrierTls;
DestrierTls *destrier_tls_start(int socket, const char *host, int verify, const char *root_file,
                            char **error);
int destrier_tls_send(DestrierTls *tls, const unsigned char *bytes, size_t length);
long destrier_tls_receive(DestrierTls *tls, unsigned char *bytes, size_t length);
void destrier_tls_end(DestrierTls *tls);
int destrier_random_bytes(unsigned char *out, size_t length);
void destrier_sha256(const unsigned char *input, size_t length, unsigned char out[32]);
void destrier_hmac_sha256(const unsigned char *key, size_t key_length, const unsigned char *input,
                        size_t length, unsigned char out[32]);
int destrier_pbkdf2_sha256(const unsigned char *password, size_t password_length,
                         const unsigned char *salt, size_t salt_length, unsigned iterations,
                         unsigned char out[32]);
void destrier_md5(const unsigned char *input, size_t length, unsigned char out[16]);

typedef struct Postgres {
    int socket;
    DestrierTls *tls;
    // Received bytes not yet read.
    unsigned char *received;
    size_t received_start;
    size_t received_end;
    size_t received_capacity;
    // The messages being written, sent together.
    Text out;
    size_t message_start;
    // The transaction status of the last ReadyForQuery: 'I' idle, 'T' in a
    // transaction, 'E' in a transaction that failed.
    char status;
    // While `status` is 'E', the failure that ended the transaction.
    char *aborted;
    // Each statement runs inside a savepoint of its own (a statement of an
    // atomic block, see `postgres_execute`).
    bool guard;
} Postgres;

// ----- Where: the URL ---------------------------------------------------------------

typedef struct Address {
    char *user;
    char *password;
    char *host;
    char *port;
    char *name;
    char *sslmode;
    char *sslrootcert;
} Address;

static void address_free(Address *address) {
    free(address->user);
    free(address->password);
    free(address->host);
    free(address->port);
    free(address->name);
    free(address->sslmode);
    free(address->sslrootcert);
}

// `%40` -> `@`.
static char *percent_decoded(const char *start, size_t length) {
    char *out = allocate_bytes(length + 1);
    size_t written = 0;
    for (size_t index = 0; index < length; index++) {
        if (start[index] == '%' && index + 2 < length &&
            isxdigit((unsigned char)start[index + 1]) &&
            isxdigit((unsigned char)start[index + 2])) {
            char hex[3] = {start[index + 1], start[index + 2], '\0'};
            out[written++] = (char)strtol(hex, NULL, 16);
            index += 2;
        } else {
            out[written++] = start[index];
        }
    }
    out[written] = '\0';
    return out;
}

static void address_set(char **field, char *value) {
    free(*field);
    *field = value;
}

// `postgres://user:password@host:port/name?sslmode=require&sslrootcert=path`;
// every part may be left out. Returns NULL, or what is wrong.
static char *address_parse(const char *url, Address *address) {
    memset(address, 0, sizeof(Address));
    const char *cursor = url;
    if (strncmp(cursor, "postgres://", 11) == 0) {
        cursor += 11;
    } else if (strncmp(cursor, "postgresql://", 13) == 0) {
        cursor += 13;
    } else {
        return text_format("the Postgres URL %s does not start with postgres://", url);
    }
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
    // The host, perhaps `[::1]`, then perhaps `:port`.
    const char *host_end = end;
    if (*cursor == '[') {
        const char *close = memchr(cursor, ']', (size_t)(end - cursor));
        if (close == NULL) {
            return text_format("the Postgres URL %s has a `[` with no `]`", url);
        }
        address->host = percent_decoded(cursor + 1, (size_t)(close - cursor - 1));
        cursor = close + 1;
        host_end = cursor;
    } else {
        const char *colon = memchr(cursor, ':', (size_t)(end - cursor));
        host_end = colon != NULL ? colon : end;
        if (host_end > cursor) {
            address->host = percent_decoded(cursor, (size_t)(host_end - cursor));
        }
        cursor = host_end;
    }
    if (*cursor == ':' && cursor + 1 < end) {
        address->port = percent_decoded(cursor + 1, (size_t)(end - cursor - 1));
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
        cursor++;
        while (*cursor != '\0') {
            size_t length = strcspn(cursor, "&");
            const char *equals = memchr(cursor, '=', length);
            if (equals != NULL) {
                size_t key_length = (size_t)(equals - cursor);
                char *value = percent_decoded(equals + 1, length - key_length - 1);
                if (key_length == 7 && strncmp(cursor, "sslmode", 7) == 0) {
                    address_set(&address->sslmode, value);
                } else if (key_length == 11 && strncmp(cursor, "sslrootcert", 11) == 0) {
                    address_set(&address->sslrootcert, value);
                } else if (key_length == 4 && strncmp(cursor, "host", 4) == 0) {
                    address_set(&address->host, value);
                } else if (key_length == 4 && strncmp(cursor, "port", 4) == 0) {
                    address_set(&address->port, value);
                } else if (key_length == 4 && strncmp(cursor, "user", 4) == 0) {
                    address_set(&address->user, value);
                } else if (key_length == 8 && strncmp(cursor, "password", 8) == 0) {
                    address_set(&address->password, value);
                } else if (key_length == 6 && strncmp(cursor, "dbname", 6) == 0) {
                    address_set(&address->name, value);
                } else {
                    free(value);  // connect_timeout, application_name and the like
                }
            }
            cursor += length;
            if (*cursor == '&') {
                cursor++;
            }
        }
    }
    // What libpq would take when left out.
    if (address->user == NULL) {
        const char *user = getenv("PGUSER");
        if (user == NULL) {
            user = getenv("USER");
        }
        address->user = copy_text(user != NULL ? user : "postgres");
    }
    if (address->password == NULL && getenv("PGPASSWORD") != NULL) {
        address->password = copy_text(getenv("PGPASSWORD"));
    }
    if (address->host == NULL) {
        address->host = copy_text("localhost");
    }
    if (address->port == NULL) {
        address->port = copy_text("5432");
    }
    if (address->name == NULL) {
        address->name = copy_text(address->user);
    }
    if (address->sslmode == NULL) {
        address->sslmode = copy_text("prefer");
    }
    return NULL;
}

// ----- Bytes in and out ----------------------------------------------------------------

static bool postgres_send(Postgres *postgres) {
    const unsigned char *bytes = (const unsigned char *)postgres->out.bytes;
    size_t length = postgres->out.length;
    postgres->out.length = 0;
    if (postgres->tls != NULL) {
        return destrier_tls_send(postgres->tls, bytes, length) == 0;
    }
    while (length > 0) {
        ssize_t sent = send(postgres->socket, bytes, length, MSG_NOSIGNAL);
        if (sent < 0) {
            if (errno == EINTR) {
                continue;
            }
            return false;
        }
        bytes += sent;
        length -= (size_t)sent;
    }
    return true;
}

// Makes `wanted` received bytes available; false when the connection ended.
static bool postgres_fill(Postgres *postgres, size_t wanted) {
    while (postgres->received_end - postgres->received_start < wanted) {
        if (postgres->received_start > 0) {
            memmove(postgres->received, postgres->received + postgres->received_start,
                    postgres->received_end - postgres->received_start);
            postgres->received_end -= postgres->received_start;
            postgres->received_start = 0;
        }
        if (postgres->received_capacity - postgres->received_end < 8192 ||
            postgres->received_capacity < wanted) {
            size_t capacity = postgres->received_capacity * 2 + 16384;
            while (capacity < wanted) {
                capacity *= 2;
            }
            postgres->received = realloc(postgres->received, capacity);
            if (postgres->received == NULL) {
                out_of_memory();
            }
            postgres->received_capacity = capacity;
        }
        unsigned char *into = postgres->received + postgres->received_end;
        size_t room = postgres->received_capacity - postgres->received_end;
        long got;
        if (postgres->tls != NULL) {
            got = destrier_tls_receive(postgres->tls, into, room);
        } else {
            do {
                got = recv(postgres->socket, into, room, 0);
            } while (got < 0 && errno == EINTR);
        }
        if (got <= 0) {
            return false;
        }
        postgres->received_end += (size_t)got;
    }
    return true;
}

static uint32_t read_32(const unsigned char *bytes) {
    return (uint32_t)bytes[0] << 24 | (uint32_t)bytes[1] << 16 | (uint32_t)bytes[2] << 8 |
           (uint32_t)bytes[3];
}

static uint16_t read_16(const unsigned char *bytes) {
    return (uint16_t)(bytes[0] << 8 | bytes[1]);
}

// The next message: its type, and its body, valid until the next call.
static bool postgres_receive(Postgres *postgres, char *type, const unsigned char **body,
                             size_t *length) {
    if (!postgres_fill(postgres, 5)) {
        return false;
    }
    const unsigned char *header = postgres->received + postgres->received_start;
    uint32_t size = read_32(header + 1);
    if (size < 4) {
        return false;
    }
    if (!postgres_fill(postgres, 1 + (size_t)size)) {
        return false;
    }
    header = postgres->received + postgres->received_start;
    *type = (char)header[0];
    *body = header + 5;
    *length = size - 4;
    postgres->received_start += 1 + (size_t)size;
    return true;
}

static void out_byte(Postgres *postgres, unsigned char byte) {
    text_add(&postgres->out, (const char *)&byte, 1);
}

static void out_32(Postgres *postgres, uint32_t value) {
    unsigned char bytes[4] = {(unsigned char)(value >> 24), (unsigned char)(value >> 16),
                              (unsigned char)(value >> 8), (unsigned char)value};
    text_add(&postgres->out, (const char *)bytes, 4);
}

static void out_16(Postgres *postgres, uint16_t value) {
    unsigned char bytes[2] = {(unsigned char)(value >> 8), (unsigned char)value};
    text_add(&postgres->out, (const char *)bytes, 2);
}

static void out_text(Postgres *postgres, const char *text) {
    text_add(&postgres->out, text, strlen(text) + 1);
}

// A message: its type (none for the first one), then its length, filled
// in by `message_end`.
static void message_start(Postgres *postgres, char type) {
    if (type != 0) {
        out_byte(postgres, (unsigned char)type);
    }
    postgres->message_start = postgres->out.length;
    out_32(postgres, 0);
}

static void message_end(Postgres *postgres) {
    uint32_t length = (uint32_t)(postgres->out.length - postgres->message_start);
    unsigned char *at = (unsigned char *)postgres->out.bytes + postgres->message_start;
    at[0] = (unsigned char)(length >> 24);
    at[1] = (unsigned char)(length >> 16);
    at[2] = (unsigned char)(length >> 8);
    at[3] = (unsigned char)length;
}

// An ErrorResponse's message, and its SQLSTATE code in `code` (6 bytes).
static char *postgres_error(const unsigned char *body, size_t length, char *code) {
    const char *message = "unknown error";
    const char *detail = NULL;
    if (code != NULL) {
        code[0] = '\0';
    }
    size_t index = 0;
    while (index < length && body[index] != 0) {
        char field = (char)body[index++];
        const char *value = (const char *)body + index;
        index += strnlen(value, length - index) + 1;
        if (field == 'M') {
            message = value;
        } else if (field == 'D') {
            detail = value;
        } else if (field == 'C') {
            if (code != NULL) {
                snprintf(code, 6, "%s", value);
            }
            // A serializable transaction that conflicts with another: its
            // atomic block runs again (runtime.c). So does one that found
            // the server's table of predicate locks full (53200, "out of
            // shared memory"): it then runs alone, once the others end.
            if (current_group != NULL &&
                (strcmp(value, "40001") == 0 || strcmp(value, "40P01") == 0 ||
                 strcmp(value, "53200") == 0)) {
                atomic_conflict = true;
            }
        }
    }
    if (detail != NULL) {
        return text_format("%s (%s)", message, detail);
    }
    return copy_text(message);
}

// ----- Signing in --------------------------------------------------------------------------

static const char base64_letters[] =
    "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

static char *base64_encode(const unsigned char *bytes, size_t length) {
    char *out = allocate_bytes((length + 2) / 3 * 4 + 1);
    size_t written = 0;
    for (size_t index = 0; index < length; index += 3) {
        uint32_t group = (uint32_t)bytes[index] << 16;
        if (index + 1 < length) {
            group |= (uint32_t)bytes[index + 1] << 8;
        }
        if (index + 2 < length) {
            group |= bytes[index + 2];
        }
        out[written++] = base64_letters[group >> 18 & 63];
        out[written++] = base64_letters[group >> 12 & 63];
        out[written++] = index + 1 < length ? base64_letters[group >> 6 & 63] : '=';
        out[written++] = index + 2 < length ? base64_letters[group & 63] : '=';
    }
    out[written] = '\0';
    return out;
}

// Decodes into `out` (room for `capacity` bytes); the length, or -1.
static long base64_decode(const char *text, size_t text_length, unsigned char *out,
                          size_t capacity) {
    uint32_t group = 0;
    int bits = 0;
    size_t written = 0;
    for (size_t index = 0; index < text_length && text[index] != '='; index++) {
        const char *found = strchr(base64_letters, text[index]);
        if (found == NULL || text[index] == '\0') {
            return -1;
        }
        group = group << 6 | (uint32_t)(found - base64_letters);
        bits += 6;
        if (bits >= 8) {
            bits -= 8;
            if (written == capacity) {
                return -1;
            }
            out[written++] = (unsigned char)(group >> bits & 0xff);
        }
    }
    return (long)written;
}

// The value of `key=` in a SCRAM message such as `r=...,s=...,i=4096`.
static char *scram_field(const char *message, size_t length, char key) {
    size_t index = 0;
    while (index < length) {
        size_t end = index;
        while (end < length && message[end] != ',') {
            end++;
        }
        if (end - index >= 2 && message[index] == key && message[index + 1] == '=') {
            char *value = allocate_bytes(end - index - 1);
            memcpy(value, message + index + 2, end - index - 2);
            value[end - index - 2] = '\0';
            return value;
        }
        index = end + 1;
    }
    return NULL;
}

static void hex_digest(const unsigned char *bytes, size_t length, char *out) {
    for (size_t index = 0; index < length; index++) {
        snprintf(out + index * 2, 3, "%02x", bytes[index]);
    }
}

static char *postgres_password_message(Postgres *postgres, const char *password) {
    message_start(postgres, 'p');
    out_text(postgres, password);
    message_end(postgres);
    return postgres_send(postgres) ? NULL : copy_text("the connection to Postgres broke");
}

static char *postgres_sasl(Postgres *postgres, const unsigned char *mechanisms, size_t length,
                           const char *password) {
    bool offered = false;
    size_t index = 0;
    while (index < length && mechanisms[index] != 0) {
        const char *mechanism = (const char *)mechanisms + index;
        if (strcmp(mechanism, "SCRAM-SHA-256") == 0) {
            offered = true;
        }
        index += strlen(mechanism) + 1;
    }
    if (!offered) {
        return copy_text("the server asks for a sign-in method other than SCRAM-SHA-256");
    }
    unsigned char random[18];
    if (destrier_random_bytes(random, sizeof random) != 0) {
        return copy_text("cannot make random bytes for signing in");
    }
    char *client_nonce = base64_encode(random, sizeof random);
    char *first_bare = text_format("n=,r=%s", client_nonce);
    char *first = text_format("n,,%s", first_bare);
    message_start(postgres, 'p');
    out_text(postgres, "SCRAM-SHA-256");
    out_32(postgres, (uint32_t)strlen(first));
    text_add_c(&postgres->out, first);
    message_end(postgres);
    free(first);
    char *failure = NULL;
    char *server_first = NULL;
    char *server_nonce = NULL;
    char *salt_text = NULL;
    char *iterations_text = NULL;
    char *final_bare = NULL;
    char *auth = NULL;
    unsigned char salted[32];
    if (!postgres_send(postgres)) {
        failure = copy_text("the connection to Postgres broke");
        goto done;
    }
    char type;
    const unsigned char *body;
    size_t body_length;
    if (!postgres_receive(postgres, &type, &body, &body_length)) {
        failure = copy_text("the connection to Postgres broke while signing in");
        goto done;
    }
    if (type == 'E') {
        failure = postgres_error(body, body_length, NULL);
        goto done;
    }
    if (type != 'R' || body_length < 4 || read_32(body) != 11) {
        failure = copy_text("unexpected answer from Postgres while signing in");
        goto done;
    }
    server_first = allocate_bytes(body_length - 4 + 1);
    memcpy(server_first, body + 4, body_length - 4);
    server_first[body_length - 4] = '\0';
    size_t server_first_length = body_length - 4;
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
    message_start(postgres, 'p');
    text_add_c(&postgres->out, final);
    message_end(postgres);
    free(final);
    if (!postgres_send(postgres) || !postgres_receive(postgres, &type, &body, &body_length)) {
        failure = copy_text("the connection to Postgres broke while signing in");
        goto done;
    }
    if (type == 'E') {
        failure = postgres_error(body, body_length, NULL);
        goto done;
    }
    if (type != 'R' || body_length < 4 || read_32(body) != 12) {
        failure = copy_text("unexpected answer from Postgres while signing in");
        goto done;
    }
    // The server proves it knows the password too.
    unsigned char server_key[32];
    unsigned char expected[32];
    destrier_hmac_sha256(salted, 32, (const unsigned char *)"Server Key", 10, server_key);
    destrier_hmac_sha256(server_key, 32, (const unsigned char *)auth, strlen(auth), expected);
    char *verifier = scram_field((const char *)body + 4, body_length - 4, 'v');
    unsigned char given[64];
    long given_length =
        verifier != NULL ? base64_decode(verifier, strlen(verifier), given, sizeof given) : -1;
    free(verifier);
    if (given_length != 32 || memcmp(given, expected, 32) != 0) {
        failure = copy_text("the server could not prove that it knows the password");
    }
done:
    free(client_nonce);
    free(first_bare);
    free(server_first);
    free(server_nonce);
    free(salt_text);
    free(iterations_text);
    free(final_bare);
    free(auth);
    return failure;
}

// Signs in, then waits until the server is ready for statements.
static char *postgres_sign_in(Postgres *postgres, Address *address) {
    message_start(postgres, 0);
    out_32(postgres, 196608);  // protocol 3.0
    out_text(postgres, "user");
    out_text(postgres, address->user);
    out_text(postgres, "database");
    out_text(postgres, address->name);
    out_text(postgres, "client_encoding");
    out_text(postgres, "UTF8");
    // Dates and instants come back as `2026-12-14` and
    // `2026-12-14 09:30:00.25+00`.
    out_text(postgres, "DateStyle");
    out_text(postgres, "ISO, YMD");
    out_text(postgres, "TimeZone");
    out_text(postgres, "UTC");
    out_text(postgres, "application_name");
    out_text(postgres, "destrier");
    out_byte(postgres, 0);
    message_end(postgres);
    if (!postgres_send(postgres)) {
        return copy_text("the connection to Postgres broke");
    }
    for (;;) {
        char type;
        const unsigned char *body;
        size_t length;
        if (!postgres_receive(postgres, &type, &body, &length)) {
            return copy_text("the connection to Postgres broke while signing in");
        }
        if (type == 'E') {
            return postgres_error(body, length, NULL);
        }
        if (type == 'Z') {
            return NULL;
        }
        if (type != 'R' || length < 4) {
            continue;  // ParameterStatus, BackendKeyData, NoticeResponse
        }
        uint32_t method = read_32(body);
        const char *password = address->password != NULL ? address->password : "";
        if (method != 0 && address->password == NULL) {
            return text_format("Postgres asks for a password for %s; put it in the URL "
                               "(postgres://user:password@host/name) or in PGPASSWORD",
                               address->user);
        }
        char *failure = NULL;
        switch (method) {
        case 0:  // signed in
            break;
        case 3:  // cleartext
            failure = postgres_password_message(postgres, password);
            break;
        case 5: {  // MD5
            if (length < 8) {
                return copy_text("unexpected answer from Postgres while signing in");
            }
            char inner_hex[33];
            char outer_hex[33];
            unsigned char digest[16];
            char *inner = text_format("%s%s", password, address->user);
            destrier_md5((const unsigned char *)inner, strlen(inner), digest);
            free(inner);
            hex_digest(digest, 16, inner_hex);
            unsigned char salted[36];
            memcpy(salted, inner_hex, 32);
            memcpy(salted + 32, body + 4, 4);
            destrier_md5(salted, 36, digest);
            hex_digest(digest, 16, outer_hex);
            char *answer = text_format("md5%s", outer_hex);
            failure = postgres_password_message(postgres, answer);
            free(answer);
            break;
        }
        case 10:  // SASL
            failure = postgres_sasl(postgres, body + 4, length - 4, password);
            break;
        default:
            return text_format("Postgres asks for a sign-in method Destrier does not support "
                               "(%u); use scram-sha-256 or md5",
                               method);
        }
        if (failure != NULL) {
            return failure;
        }
    }
}

// ----- Connecting ------------------------------------------------------------------------

static int socket_connect(Address *address, char **failure) {
    if (address->host[0] == '/') {
        // A folder holding the server's socket, as libpq allows.
        struct sockaddr_un place;
        memset(&place, 0, sizeof place);
        place.sun_family = AF_UNIX;
        snprintf(place.sun_path, sizeof place.sun_path, "%s/.s.PGSQL.%s", address->host,
                 address->port);
        int fd = socket(AF_UNIX, SOCK_STREAM, 0);
        if (fd < 0 || connect(fd, (struct sockaddr *)&place, sizeof place) != 0) {
            *failure = text_format("cannot connect to Postgres at %s: %s", place.sun_path,
                                   strerror(errno));
            if (fd >= 0) {
                close(fd);
            }
            return -1;
        }
        return fd;
    }
    struct addrinfo hints;
    memset(&hints, 0, sizeof hints);
    hints.ai_family = AF_UNSPEC;
    hints.ai_socktype = SOCK_STREAM;
    struct addrinfo *found = NULL;
    int result = getaddrinfo(address->host, address->port, &hints, &found);
    if (result != 0) {
        *failure = text_format("cannot find the Postgres host %s: %s", address->host,
                               gai_strerror(result));
        return -1;
    }
    int fd = -1;
    int last_error = 0;
    for (struct addrinfo *each = found; each != NULL; each = each->ai_next) {
        fd = socket(each->ai_family, each->ai_socktype, each->ai_protocol);
        if (fd < 0) {
            last_error = errno;
            continue;
        }
        if (connect(fd, each->ai_addr, each->ai_addrlen) == 0) {
            break;
        }
        last_error = errno;
        close(fd);
        fd = -1;
    }
    freeaddrinfo(found);
    if (fd < 0) {
        *failure = text_format("cannot connect to Postgres at %s:%s: %s", address->host,
                               address->port, strerror(last_error));
        return -1;
    }
    int on = 1;
    setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &on, sizeof on);
    return fd;
}

static void postgres_close(Postgres *postgres) {
    if (postgres->socket >= 0) {
        // Terminate, politely.
        message_start(postgres, 'X');
        message_end(postgres);
        postgres_send(postgres);
    }
    destrier_tls_end(postgres->tls);
    if (postgres->socket >= 0) {
        close(postgres->socket);
    }
    free(postgres->received);
    free(postgres->out.bytes);
    free(postgres->aborted);
    free(postgres);
}

static char *postgres_connect(Database *database, Connection *connection) {
    Address address;
    char *failure = address_parse(database->address, &address);
    if (failure != NULL) {
        address_free(&address);
        return failure;
    }
    // sslmode as libpq reads it: whether to ask for TLS, whether it must be
    // used, and how much of the server's certificate to check.
    const char *mode = address.sslmode;
    bool ask = true;
    bool must = false;
    int verify = 0;
    if (strcmp(mode, "disable") == 0 || strcmp(mode, "allow") == 0) {
        ask = false;
    } else if (strcmp(mode, "prefer") == 0) {
        must = false;
    } else if (strcmp(mode, "require") == 0) {
        must = true;
        verify = address.sslrootcert != NULL ? 1 : 0;
    } else if (strcmp(mode, "verify-ca") == 0) {
        must = true;
        verify = 1;
    } else if (strcmp(mode, "verify-full") == 0) {
        must = true;
        verify = 2;
    } else {
        failure = text_format("unknown sslmode %s: use disable, prefer, require, verify-ca or "
                              "verify-full",
                              mode);
        address_free(&address);
        return failure;
    }
    if (address.host[0] == '/') {
        ask = false;  // a local socket needs no TLS
        must = false;
    }
    int fd = socket_connect(&address, &failure);
    if (fd < 0) {
        address_free(&address);
        return failure;
    }
    Postgres *postgres = allocate_bytes(sizeof(Postgres));
    memset(postgres, 0, sizeof(Postgres));
    postgres->socket = fd;
    if (ask) {
        message_start(postgres, 0);
        out_32(postgres, 80877103);  // SSLRequest
        message_end(postgres);
        unsigned char answer = 0;
        ssize_t got = -1;
        if (postgres_send(postgres)) {
            do {
                got = recv(fd, &answer, 1, 0);
            } while (got < 0 && errno == EINTR);
        }
        if (got != 1) {
            failure = copy_text("the connection to Postgres broke");
        } else if (answer == 'S') {
            postgres->tls =
                destrier_tls_start(fd, address.host, verify, address.sslrootcert, &failure);
            if (postgres->tls == NULL && failure == NULL) {
                failure = copy_text("cannot start TLS");
            }
        } else if (must) {
            failure = text_format("the Postgres server at %s does not offer TLS, which "
                                  "sslmode=%s requires",
                                  address.host, mode);
        }
    }
    if (failure == NULL) {
        failure = postgres_sign_in(postgres, &address);
    }
    address_free(&address);
    if (failure != NULL) {
        postgres_close(postgres);
        return failure;
    }
    connection->handle = postgres;
    return NULL;
}

static void postgres_disconnect(Connection *connection) {
    postgres_close(connection->handle);
}

// ----- Statements -----------------------------------------------------------------------

// Result cells of a column of this type.
static char column_tag(uint32_t type) {
    switch (type) {
    case 16:  // bool
        return 'b';
    case 20:  // int8
    case 21:  // int2
    case 23:  // int4
    case 26:  // oid
        return 'i';
    case 700:   // float4
    case 701:   // float8
    case 1700:  // numeric
        return 'r';
    default:
        return 't';
    }
}

// Reads the answers until ReadyForQuery, gathering rows into `cells`.
static char *postgres_answers(Postgres *postgres, Cells *cells, int64_t *columns,
                              int64_t *changed, char *code) {
    char *failure = NULL;
    char *tags = NULL;
    int64_t tag_count = 0;
    for (;;) {
        char type;
        const unsigned char *body;
        size_t length;
        if (!postgres_receive(postgres, &type, &body, &length)) {
            free(failure);
            free(tags);
            return NULL;  // the caller reports the broken connection
        }
        switch (type) {
        case 'T': {  // RowDescription
            tag_count = read_16(body);
            free(tags);
            tags = allocate_bytes((size_t)tag_count + 1);
            size_t index = 2;
            for (int64_t column = 0; column < tag_count; column++) {
                index += strnlen((const char *)body + index, length - index) + 1;
                if (index + 18 > length) {
                    break;
                }
                tags[column] = column_tag(read_32(body + index + 6));
                index += 18;
            }
            if (columns != NULL) {
                *columns = tag_count;
            }
            break;
        }
        case 'D': {  // DataRow
            int64_t count = read_16(body);
            size_t index = 2;
            for (int64_t column = 0; column < count && index + 4 <= length; column++) {
                int32_t size = (int32_t)read_32(body + index);
                index += 4;
                char tag = tags != NULL && column < tag_count ? tags[column] : 't';
                if (size < 0) {
                    cells_add(cells, tagged('n', "", 0));
                } else if (tag == 'b') {
                    cells_add(cells, tagged_c('b', body[index] == 't' ? "1" : "0"));
                } else {
                    cells_add(cells, tagged(tag, (const char *)body + index, (size_t)size));
                }
                if (size > 0) {
                    index += (size_t)size;
                }
            }
            break;
        }
        case 'C': {  // CommandComplete: `INSERT 0 3`, `UPDATE 2`, `SELECT 5`
            const char *tag = (const char *)body;
            const char *last = strrchr(tag, ' ');
            if (changed != NULL && last != NULL && strncmp(tag, "SELECT", 6) != 0) {
                *changed = strtoll(last + 1, NULL, 10);
            }
            break;
        }
        case 'E':
            if (failure == NULL) {
                failure = postgres_error(body, length, code);
            }
            break;
        case 'Z':
            free(tags);
            postgres->status = length > 0 ? (char)body[0] : 'I';
            if (failure == NULL && code != NULL) {
                code[0] = '\0';
            }
            return failure != NULL ? failure : copy_text("");
        default:  // ParseComplete, BindComplete, NoData, notices
            break;
        }
    }
}

#define STATEMENT_SAVEPOINT "destrier_statement"

// Adds the extended-protocol messages that run `statement`, which has no
// parameters and gives no rows, without a Sync.
static void postgres_plain(Postgres *postgres, const char *statement) {
    message_start(postgres, 'P');
    out_text(postgres, "");
    out_text(postgres, statement);
    out_16(postgres, 0);
    message_end(postgres);
    message_start(postgres, 'B');
    out_text(postgres, "");
    out_text(postgres, "");
    out_16(postgres, 0);
    out_16(postgres, 0);
    out_16(postgres, 0);
    message_end(postgres);
    message_start(postgres, 'E');
    out_text(postgres, "");
    out_32(postgres, 0);
    message_end(postgres);
}

// Runs the statement once; `typed` gives each parameter the type of its
// value instead of letting the server infer it.
static char *postgres_run(Postgres *postgres, const char *statement, List *parameters,
                          bool typed, Cells *cells, int64_t *columns, int64_t *changed,
                          char *code, bool *broken) {
    int64_t count = parameters != NULL ? parameters->length : 0;
    if (parameters == NULL) {
        // A command: the simple protocol, which allows several at once.
        message_start(postgres, 'Q');
        if (postgres->guard) {
            char *guarded = text_format("SAVEPOINT " STATEMENT_SAVEPOINT ";\n%s;\nRELEASE "
                                        "SAVEPOINT " STATEMENT_SAVEPOINT,
                                        statement);
            out_text(postgres, guarded);
            free(guarded);
        } else {
            out_text(postgres, statement);
        }
        message_end(postgres);
    } else {
        // The savepoint, the statement and its release go in one round
        // trip: after a failure, the server skips to the Sync.
        if (postgres->guard) {
            postgres_plain(postgres, "SAVEPOINT " STATEMENT_SAVEPOINT);
        }
        message_start(postgres, 'P');
        out_text(postgres, "");
        out_text(postgres, statement);
        out_16(postgres, (uint16_t)count);
        for (int64_t index = 0; index < count; index++) {
            String *value;
            memcpy(&value, parameters->data + (size_t)index * sizeof(String *), sizeof(String *));
            uint32_t type = 0;
            if (typed) {
                switch (value->bytes[0]) {
                case 'i':
                    type = 20;
                    break;
                case 'r':
                    type = 701;
                    break;
                case 'b':
                    type = 16;
                    break;
                case 't':
                    type = 25;
                    break;
                case 'd':
                    type = 1082;  // date
                    break;
                case 's':
                    type = 1184;  // timestamptz
                    break;
                case 'u':
                    type = 2950;  // uuid
                    break;
                default:
                    type = 0;
                    break;
                }
            }
            out_32(postgres, type);
        }
        message_end(postgres);
        message_start(postgres, 'B');
        out_text(postgres, "");
        out_text(postgres, "");
        out_16(postgres, 0);  // every parameter as text
        out_16(postgres, (uint16_t)count);
        for (int64_t index = 0; index < count; index++) {
            String *value;
            memcpy(&value, parameters->data + (size_t)index * sizeof(String *), sizeof(String *));
            switch (value->bytes[0]) {
            case 'n':
                out_32(postgres, 0xffffffffu);
                break;
            case 'b': {
                const char *word = value->bytes[1] == '1' ? "true" : "false";
                out_32(postgres, (uint32_t)strlen(word));
                text_add_c(&postgres->out, word);
                break;
            }
            case 's':
                // An instant's text is in UTC: say so, whatever the
                // session's time zone.
                out_32(postgres, (uint32_t)(value->length - 1 + 3));
                text_add(&postgres->out, value->bytes + 1, (size_t)(value->length - 1));
                text_add_c(&postgres->out, "+00");
                break;
            default:
                out_32(postgres, (uint32_t)(value->length - 1));
                text_add(&postgres->out, value->bytes + 1, (size_t)(value->length - 1));
                break;
            }
        }
        out_16(postgres, 0);  // every result as text
        message_end(postgres);
        message_start(postgres, 'D');
        out_byte(postgres, 'P');
        out_text(postgres, "");
        message_end(postgres);
        message_start(postgres, 'E');
        out_text(postgres, "");
        out_32(postgres, 0);
        message_end(postgres);
        if (postgres->guard) {
            postgres_plain(postgres, "RELEASE SAVEPOINT " STATEMENT_SAVEPOINT);
        }
        message_start(postgres, 'S');
        message_end(postgres);
    }
    if (!postgres_send(postgres)) {
        *broken = true;
        return copy_text("the connection to Postgres broke");
    }
    char *answer = postgres_answers(postgres, cells, columns, changed, code);
    if (answer == NULL) {
        *broken = true;
        return copy_text("the connection to Postgres broke");
    }
    if (answer[0] == '\0') {
        free(answer);
        return NULL;
    }
    return answer;
}

// A statement of an atomic block that failed (a unique column, a check)
// is undone alone, back to its savepoint, so that the transaction goes on:
// the block may let the failure go (`match`) and its other writes are still
// committed. Postgres would otherwise end the whole transaction at the
// first failure and turn the block's COMMIT into a silent ROLLBACK. A
// conflict (40001, 40P01, 53200) is not undone: the block runs again.
static void postgres_statement_undo(Connection *connection, const char *failure) {
    Postgres *postgres = connection->handle;
    if (failure == NULL || !postgres->guard || connection->broken || postgres->status != 'E' ||
        atomic_conflict) {
        return;
    }
    postgres->guard = false;
    Cells ignored = {0};
    char *error = postgres_run(postgres,
                               "ROLLBACK TO SAVEPOINT " STATEMENT_SAVEPOINT
                               ";\nRELEASE SAVEPOINT " STATEMENT_SAVEPOINT,
                               NULL, false, &ignored, NULL, NULL, NULL, &connection->broken);
    cells_free(&ignored);
    free(error);
    postgres->guard = true;
}

static void postgres_guard(Connection *connection, bool guard) {
    Postgres *postgres = connection->handle;
    postgres->guard = guard;
}

static char *postgres_execute(Connection *connection, const char *statement, List *parameters,
                              Expected *expected, Cells *cells, int64_t *columns,
                              int64_t *changed) {
    (void)expected;  // the schema was checked when connecting
    Postgres *postgres = connection->handle;
    char code[6];
    char *failure = postgres_run(postgres, statement, parameters, false, cells, columns, changed,
                                 code, &connection->broken);
    postgres_statement_undo(connection, failure);
    // A parameter whose type the server cannot infer (`SELECT $1`): again,
    // with the types of the values.
    if (failure != NULL && !connection->broken && strcmp(code, "42P18") == 0) {
        free(failure);
        cells_free(cells);
        failure = postgres_run(postgres, statement, parameters, true, cells, columns, changed,
                               code, &connection->broken);
        postgres_statement_undo(connection, failure);
    }
    if (postgres->status != 'E') {
        free(postgres->aborted);
        postgres->aborted = NULL;
    } else if (postgres->aborted == NULL && failure != NULL) {
        postgres->aborted = copy_text(failure);
    }
    return failure;
}

static const char *postgres_aborted(Connection *connection) {
    Postgres *postgres = connection->handle;
    return postgres->status == 'E' ? postgres->aborted : NULL;
}

// ----- The schema -----------------------------------------------------------------------

// The lines of `text` (split in place), for comparing descriptions.
static bool has_line(char **lines, size_t count, const char *line) {
    for (size_t index = 0; index < count; index++) {
        if (strcmp(lines[index], line) == 0) {
            return true;
        }
    }
    return false;
}

static char *postgres_create(Connection *connection, const char *schema, const char *name,
                             const char *also) {
    char *creation = schema_section(schema, DRIVER_POSTGRES);
    Text script = {0};
    text_add_c(&script, "BEGIN;\n");
    char **statements = NULL;
    size_t count = split_in_place(creation, '\x1f', &statements);
    for (size_t index = 0; index < count; index++) {
        text_add_c(&script, statements[index]);
        text_add_c(&script, ";\n");
    }
    free(statements);
    if (also != NULL) {
        text_add_c(&script, also);
    }
    text_add_c(&script, "COMMIT;");
    char *failure = NULL;
    char *error = driver_command(connection, script.bytes);
    free(script.bytes);
    if (error != NULL) {
        failure = text_format("cannot create the tables of %s: %s", name, error);
        free(error);
        if (!connection->broken) {
            char *ignored = driver_command(connection, "ROLLBACK");
            free(ignored);
        }
    }
    free(creation);
    return failure;
}

static char *postgres_compare(Connection *connection, const char *schema, const char *name,
                              bool *empty) {
    char *check = schema_section(schema, SECTION_CHECK(DRIVER_POSTGRES));
    char *expected = schema_section(schema, SECTION_EXPECTED(DRIVER_POSTGRES));
    Cells cells = {0};
    int64_t columns = 0;
    int64_t changed = 0;
    List none = {0};
    *empty = false;
    char *failure = postgres_execute(connection, check, &none, NULL, &cells, &columns, &changed);
    if (failure == NULL && (cells.count != 2 || cells.items[0]->bytes[0] != 'i')) {
        failure = copy_text("cannot read the schema of the database");
    }
    if (failure != NULL) {
        char *message = text_format("cannot read the schema of %s: %s", name, failure);
        free(failure);
        failure = message;
    } else if (strtoll(cells.items[0]->bytes + 1, NULL, 10) == 0) {
        // None of the tables exists.
        *empty = true;
    } else {
        const char *found = cells.items[1]->bytes + 1;
        if (strcmp(found, expected) != 0) {
            char *found_copy = copy_text(found);
            char **found_lines = NULL;
            char **expected_lines = NULL;
            size_t found_count = split_in_place(found_copy, '\n', &found_lines);
            size_t expected_count = split_in_place(expected, '\n', &expected_lines);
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
                    "the database does not match the schema declared for %s: it has no %s",
                    name, missing);
            } else {
                failure = text_format("the database does not match the schema declared for "
                                      "%s: it has %s, which the schema does not declare",
                                      name, extra != NULL ? extra : "something else");
            }
            free(found_lines);
            free(expected_lines);
            free(found_copy);
        }
    }
    cells_free(&cells);
    free(check);
    free(expected);
    return failure;
}

// ----- Migrations ---------------------------------------------------------------------

#define MIGRATION_TABLE "\"destrier_migration\""

static char *driver_compare(Connection *connection, const char *schema, const char *name,
                            bool *empty) {
    return connection->driver == DRIVER_SQLITE ? sqlite_compare(connection, schema, name, empty)
           : driver_is_mysql(connection->driver)
               ? mysql_compare(connection, schema, name, empty)
           : connection->driver == DRIVER_MONGO
               ? mongo_compare(connection, schema, name, empty)
           : connection->driver == DRIVER_REDIS
               ? redis_tables_compare(connection, schema, name, empty)
               : postgres_compare(connection, schema, name, empty);
}

static char *driver_create(Connection *connection, const char *schema, const char *name,
                           const char *also) {
    return connection->driver == DRIVER_SQLITE ? sqlite_create(connection, schema, name, also)
           : driver_is_mysql(connection->driver)
               ? mysql_create(connection, schema, name, also)
           : connection->driver == DRIVER_MONGO
               ? mongo_create(connection, schema, name, also)
           : connection->driver == DRIVER_REDIS
               ? redis_tables_create(connection, schema, name, also)
               : postgres_create(connection, schema, name, also);
}

// `text` as a SQL string literal.
static char *sql_text(const char *text) {
    Text out = {0};
    text_add_c(&out, "'");
    for (const char *cursor = text; *cursor != '\0'; cursor++) {
        if (*cursor == '\'') {
            text_add_c(&out, "'");
        }
        text_add(&out, cursor, 1);
    }
    text_add_c(&out, "'");
    return out.bytes;
}

// Runs a query with no parameters, giving its cells.
static char *driver_query(Connection *connection, const char *statement, Cells *cells,
                          int64_t *columns) {
    int64_t changed = 0;
    List none = {0};
    return driver_execute(connection, statement, &none, NULL, cells, columns, &changed);
}

// MySQL keys only text of a known length.
static const char *migration_table_statement(int driver) {
    if (driver_is_document(driver)) {
        return "{\"create\": \"destrier_migration\"}";
    }
    if (driver_is_mysql(driver)) {
        return "CREATE TABLE IF NOT EXISTS " MIGRATION_TABLE " (\"database\" VARCHAR(255) NOT "
               "NULL, \"name\" VARCHAR(255) NOT NULL, \"applied\" TEXT NOT NULL, PRIMARY KEY "
               "(\"database\", \"name\")) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin";
    }
    return "CREATE TABLE IF NOT EXISTS " MIGRATION_TABLE " (\"database\" TEXT NOT NULL, "
           "\"name\" TEXT NOT NULL, \"applied\" TEXT NOT NULL, PRIMARY KEY (\"database\", "
           "\"name\"))";
}

// The statement that records `migration` as applied to `database`.
static char *migration_record(Connection *connection, const char *database,
                              const char *migration) {
    char *quoted_database = sql_text(database);
    char *quoted_name = sql_text(migration);
    if (driver_is_document(connection->driver)) {
        // The time as the program knows it, in UTC.
        time_t now = time(NULL);
        struct tm moment;
        gmtime_r(&now, &moment);
        char applied[32];
        strftime(applied, sizeof applied, "'%Y-%m-%d %H:%M:%S'", &moment);
        char *statement = text_format("INSERT INTO " MIGRATION_TABLE
                                      " (\"database\", \"name\", \"applied\") VALUES (%s, %s, %s)",
                                      quoted_database, quoted_name, applied);
        free(quoted_database);
        free(quoted_name);
        return statement;
    }
    char *statement = text_format(
        "INSERT INTO " MIGRATION_TABLE " VALUES (%s, %s, %s)", quoted_database, quoted_name,
        connection->driver == DRIVER_SQLITE   ? "datetime('now')"
        : driver_is_mysql(connection->driver) ? "CAST(UTC_TIMESTAMP() AS CHAR)"
                                              : "now()::text");
    free(quoted_database);
    free(quoted_name);
    return statement;
}

// The migrations recorded for `database`, in `*names` (cells with a tag
// letter); none when the table of migrations does not exist yet.
static char *migrations_applied(Connection *connection, const char *database, Cells *names) {
    Cells cells = {0};
    int64_t columns = 0;
    const char *exists =
        connection->driver == DRIVER_SQLITE
            ? "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = "
              "'destrier_migration'"
        : driver_is_mysql(connection->driver)
            ? "SELECT count(*) FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE() AND "
              "TABLE_NAME = 'destrier_migration'"
        : driver_is_document(connection->driver)
            ? "SELECT count(*) FROM \"destrier_migration\""
            : "SELECT count(*) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace "
              "WHERE n.nspname = current_schema() AND c.relname = 'destrier_migration'";
    char *failure = driver_query(connection, exists, &cells, &columns);
    if (failure != NULL) {
        return failure;
    }
    bool found = cells.count == 1 && strcmp(cells.items[0]->bytes, "i0") != 0;
    cells_free(&cells);
    if (!found) {
        return NULL;
    }
    char *quoted = sql_text(database);
    char *query = text_format("SELECT \"name\" FROM " MIGRATION_TABLE
                              " WHERE \"database\" = %s ORDER BY \"name\"",
                              quoted);
    free(quoted);
    failure = driver_query(connection, query, names, &columns);
    free(query);
    return failure;
}

static bool has_cell(Cells *cells, const char *text) {
    for (size_t index = 0; index < cells->count; index++) {
        if (strcmp(cells->items[index]->bytes + 1, text) == 0) {
            return true;
        }
    }
    return false;
}

// The first migration recorded that is not one of `names`: one applied by
// a newer program.
static const char *migration_unknown(Cells *applied, char **names, size_t count) {
    for (size_t index = 0; index < applied->count; index++) {
        const char *name = applied->items[index]->bytes + 1;
        if (!has_line(names, count, name)) {
            return name;
        }
    }
    return NULL;
}

// Creates the schema or checks it, on the first use of a database. With
// migrations (the schema's fifth section: the database's name, then the
// migrations), a new database is created and every migration recorded; an
// existing one must have had exactly those migrations.
static char *schema_ready(Database *database, Connection *connection, const char *schema) {
    const char *name = database->name;
    char *history = schema_section(schema, SECTION_HISTORY);
    bool empty = false;
    char *failure = driver_compare(connection, schema, name, &empty);
    if (history[0] == '\0') {
        free(history);
        if (failure == NULL && empty) {
            failure = driver_create(connection, schema, name, NULL);
        }
        // A table the program adds when the database has the others: the
        // admin's accounts, in a database another program made.
        char *added = schema_section(schema, SECTION_ADDED(connection->driver));
        if (failure != NULL && !empty && added[0] != '\0') {
            char *error = driver_command(connection, added);
            free(error);
            free(failure);
            failure = driver_compare(connection, schema, name, &empty);
        }
        free(added);
        return failure;
    }
    char **parts = NULL;
    size_t count = split_in_place(history, '\x1f', &parts);
    const char *short_name = parts[0];
    char **names = parts + 1;
    size_t name_count = count - 1;
    Cells applied = {0};
    char *error = migrations_applied(connection, short_name, &applied);
    if (error != NULL) {
        free(failure);
        failure = text_format("cannot read the migrations of %s: %s", name, error);
        free(error);
    } else if (applied.count == 0) {
        if (failure == NULL && empty) {
            // A new database: as declared, with every migration recorded.
            Text also = {0};
            text_add_c(&also, migration_table_statement(connection->driver));
            text_add_c(&also, ";\n");
            for (size_t index = 0; index < name_count; index++) {
                char *record = migration_record(connection, short_name, names[index]);
                text_add_c(&also, record);
                text_add_c(&also, ";\n");
                free(record);
            }
            failure = driver_create(connection, schema, name, also.bytes);
            free(also.bytes);
        } else {
            free(failure);
            failure = copy_text("the database has no record of its migrations: run `dst "
                                "migrate` to apply or record them");
        }
    } else {
        const char *unknown = migration_unknown(&applied, names, name_count);
        Text pending = {0};
        for (size_t index = 0; index < name_count; index++) {
            if (!has_cell(&applied, names[index])) {
                text_add_c(&pending, pending.length > 0 ? ", " : "");
                text_add_c(&pending, names[index]);
            }
        }
        if (unknown != NULL) {
            free(failure);
            failure = text_format("the database has had the migration %s, which this program does not "
                                  "have: it was migrated by a newer program",
                                  unknown);
        } else if (pending.length > 0) {
            free(failure);
            failure = text_format("the database has migrations to apply: %s; run `dst migrate`, or "
                                  "declare the database with `migrate on open`",
                                  pending.bytes);
        }
        free(pending.bytes);
    }
    cells_free(&applied);
    free(parts);
    free(history);
    return failure;
}

// ----- Derived indexes ------------------------------------------------------------------

// The derived indexes a database has, as cells: name, table, name, table...
static char *indexes_found(Connection *connection, const char *schema, Cells *found) {
    char *list = schema_section(schema, SECTION_INDEX_LIST(connection->driver));
    int64_t columns = 0;
    char *failure = list[0] == '\0' ? NULL : driver_query(connection, list, found, &columns);
    free(list);
    return failure;
}

static bool index_found(Cells *found, const char *name) {
    for (size_t index = 0; index < found->count; index += 2) {
        if (strcmp(found->items[index]->bytes + 1, name) == 0) {
            return true;
        }
    }
    return false;
}

// Creates the indexes derived from the program's queries that the database
// lacks, when the program first uses it. Indexes are only ever added: one
// the program no longer needs may serve another program, and `dst migrate`
// lists it. A failure is said on standard error and the program goes on:
// the statements give the same rows without the index.
static void indexes_made(Database *database, Connection *connection, const char *schema) {
    char *names_text = schema_section(schema, SECTION_INDEX_NAMES);
    char *list = schema_section(schema, SECTION_INDEX_LIST(connection->driver));
    bool kept = list[0] != '\0';
    free(list);
    // A backend with no query listing them (Redis) keeps none.
    if (names_text[0] == '\0' || !kept) {
        free(names_text);
        return;
    }
    char *statements_text = schema_section(schema, SECTION_INDEXES(connection->driver));
    char **names = NULL;
    char **statements = NULL;
    size_t count = split_in_place(names_text, '\x1f', &names);
    size_t statement_count = split_in_place(statements_text, '\x1f', &statements);
    Cells found = {0};
    char *failure = indexes_found(connection, schema, &found);
    if (failure != NULL) {
        fprintf(stderr, "%s: cannot read the indexes of the database: %s\n", database->name,
                failure);
        free(failure);
        count = 0;
    }
    for (size_t index = 0; index < count && index < statement_count; index++) {
        if (index_found(&found, names[index])) {
            continue;
        }
        if (sql_log()) {
            fprintf(stderr, "sql %s: %s\n", database->name, statements[index]);
        }
        char *error = driver_command(connection, statements[index]);
        if (error == NULL) {
            continue;
        }
        // Another program starting at the same time may have made it.
        Cells again = {0};
        char *second = indexes_found(connection, schema, &again);
        bool made = second == NULL && index_found(&again, names[index]);
        free(second);
        cells_free(&again);
        if (!made) {
            fprintf(stderr, "%s: cannot create the index %s: %s\n", database->name, names[index],
                    error);
        }
        free(error);
    }
    cells_free(&found);
    free(names);
    free(statements);
    free(names_text);
    free(statements_text);
}

// ----- Vector indexes kept by the program (vectors.c) --------------------------------

// Reads the schema's indexed vector columns, for the drivers whose index
// the program keeps, and makes what records their changes.
static void vectors_made(Database *database, Connection *connection, const char *schema) {
    int driver = connection->driver;
    if (driver != DRIVER_SQLITE && driver != DRIVER_MONGO && driver != DRIVER_REDIS) {
        return;
    }
    char *text = schema_section(schema, SECTION_VECTORS);
    if (text[0] == '\0') {
        free(text);
        return;
    }
    VectorIndexes *indexes = vector_indexes_parse(text);
    free(text);
    for (size_t at = 0; at < indexes->count && driver == DRIVER_SQLITE; at++) {
        char *statements = sqlite_vector_setup(&indexes->items[at]);
        if (sql_log()) {
            fprintf(stderr, "sql %s: %s\n", database->name, statements);
        }
        char *error = NULL;
        sqlite3 *db = ((Sqlite *)connection->handle)->db;
        if (sqlite3_exec(db, statements, NULL, NULL, &error) != SQLITE_OK) {
            fprintf(stderr, "%s: cannot record the changes of the vector index on %s.%s: %s\n",
                    database->name, indexes->items[at].table, indexes->items[at].column,
                    error != NULL ? error : sqlite3_errmsg(db));
            sqlite3_free(error);
            // Searches stay exact.
            indexes->items[at].table[0] = '\0';
        }
        free(statements);
    }
    database->vectors = indexes;
    // Each graph is built now, in the background, rather than at the first
    // search: searches made meanwhile read every row.
    for (size_t at = 0; at < indexes->count; at++) {
        vector_index_build_later(database, &indexes->items[at]);
    }
}

// MongoDB and Redis build their graphs in mongo.c and redis_tables.c.
static char *mongo_vector_build(Database *database, VectorIndex *index);
static char *redis_tables_vector_build(Connection *connection, VectorIndex *index);
static char *redis_tables_vector_sync(Connection *connection, VectorIndex *index);

typedef struct VectorBuild {
    Database *database;
    VectorIndex *index;
} VectorBuild;

static double vector_build_clock(void) {
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    return (double)now.tv_sec * 1000.0 + (double)now.tv_nsec / 1e6;
}

// A thread of its own building one graph, on a connection of its own (the
// pool's; MongoDB's index keeps its own), holding `syncing` meanwhile.
static void *vector_build_main(void *argument) {
    VectorBuild *build = argument;
    Database *database = build->database;
    VectorIndex *index = build->index;
    free(build);
    double started = vector_build_clock();
    pthread_mutex_lock(&index->syncing);
    char *failure = NULL;
    if (database->driver == DRIVER_MONGO) {
        // The schema is made (or checked) first, under the database's lock.
        pthread_mutex_lock(&database->lock);
        pthread_mutex_unlock(&database->lock);
        failure = mongo_vector_build(database, index);
    } else {
        // No schema: the database's first user made it, holding the lock
        // this waits for.
        // A graph already built only takes in the changes made since (many
        // of them, or a search would have); one not built, worn or out of
        // date is built from every row.
        Connection *connection = NULL;
        failure = connection_take(database, NULL, &connection);
        if (failure == NULL) {
            pthread_rwlock_rdlock(&index->lock);
            bool current = index->built && !vector_index_worn(index);
            pthread_rwlock_unlock(&index->lock);
            bool sqlite = database->driver == DRIVER_SQLITE;
            sqlite3 *db = sqlite ? ((Sqlite *)connection->handle)->db : NULL;
            if (current) {
                failure = sqlite ? sqlite_vector_sync(db, database, database, index, true)
                                 : redis_tables_vector_sync(connection, index);
                free(failure);
                failure = NULL;
                pthread_rwlock_rdlock(&index->lock);
                current = index->built;
                pthread_rwlock_unlock(&index->lock);
            }
            if (!current) {
                failure = sqlite ? sqlite_vector_build(db, database, index)
                                 : redis_tables_vector_build(connection, index);
            }
            connection_give_back(database, connection, connection->broken);
        }
    }
    pthread_mutex_unlock(&index->syncing);
    if (sql_log()) {
        if (failure != NULL) {
            fprintf(stderr, "sql %s: cannot build the vector index of %s.%s: %s\n",
                    database->name, index->table, index->column, failure);
        } else {
            pthread_rwlock_rdlock(&index->lock);
            size_t rows = index->graph.count - index->graph.deleted;
            pthread_rwlock_unlock(&index->lock);
            fprintf(stderr, "sql %s: built the vector index of %s.%s (%zu rows) in %.1f ms\n",
                    database->name, index->table, index->column, rows,
                    vector_build_clock() - started);
        }
    }
    free(failure);
    atomic_store_explicit(&index->building, false, memory_order_release);
    return NULL;
}

// Builds an index's graph in the background, unless a build is under way
// (or the index could not be set up).
static void vector_index_build_later(Database *database, VectorIndex *index) {
    if (database == NULL || index->table[0] == '\0' ||
        atomic_exchange_explicit(&index->building, true, memory_order_acq_rel)) {
        return;
    }
    VectorBuild *build = allocate_bytes(sizeof(VectorBuild));
    build->database = database;
    build->index = index;
    pthread_attr_t attributes;
    pthread_attr_init(&attributes);
    pthread_attr_setdetachstate(&attributes, PTHREAD_CREATE_DETACHED);
    pthread_t thread;
    if (pthread_create(&thread, &attributes, vector_build_main, build) != 0) {
        free(build);
        atomic_store_explicit(&index->building, false, memory_order_release);
    }
    pthread_attr_destroy(&attributes);
}

typedef struct DatabaseOpen {
    Database *database;
    char *schema;
} DatabaseOpen;

static void *database_open_main(void *argument) {
    DatabaseOpen *open = argument;
    Connection *connection = NULL;
    char *failure = connection_take(open->database, open->schema, &connection);
    if (failure == NULL) {
        connection_give_back(open->database, connection, false);
    } else {
        if (sql_log()) {
            fprintf(stderr, "sql %s: cannot open the database at start: %s\n",
                    open->database->name, failure);
        }
        free(failure);
    }
    free(open->schema);
    free(open);
    return NULL;
}

// Opens a database in the background (made or checked, its derived indexes
// added and its vector indexes started), when the program starts.
static void database_open_later(Database *database, const char *schema) {
    if (database->ready) {
        return;
    }
    DatabaseOpen *open = allocate_bytes(sizeof(DatabaseOpen));
    open->database = database;
    open->schema = copy_text(schema);
    pthread_attr_t attributes;
    pthread_attr_init(&attributes);
    pthread_attr_setdetachstate(&attributes, PTHREAD_CREATE_DETACHED);
    pthread_t thread;
    if (pthread_create(&thread, &attributes, database_open_main, open) != 0) {
        free(open->schema);
        free(open);
    }
    pthread_attr_destroy(&attributes);
}

// Says which derived indexes the database has that this program does not
// derive, with the statement dropping each (`dst migrate`).
static void indexes_unused(Connection *connection, const char *schema, const char *name) {
    char *list = schema_section(schema, SECTION_INDEX_LIST(connection->driver));
    bool kept = list[0] != '\0';
    free(list);
    if (!kept) {
        return;
    }
    Cells found = {0};
    char *failure = indexes_found(connection, schema, &found);
    if (failure != NULL) {
        fprintf(stderr, "%s: cannot read the indexes of the database: %s\n", name, failure);
        free(failure);
        return;
    }
    char *names_text = schema_section(schema, SECTION_INDEX_NAMES);
    char **names = NULL;
    size_t count = split_in_place(names_text, '\x1f', &names);
    for (size_t index = 0; index + 1 < found.count; index += 2) {
        const char *index_name = found.items[index]->bytes + 1;
        const char *table = found.items[index + 1]->bytes + 1;
        if (has_line(names, count, index_name)) {
            continue;
        }
        if (connection->driver == DRIVER_MONGO) {
            printf("%s: index %s of collection %s is not used by this program; to drop it: "
                   "db.%s.dropIndex(\"%s\")\n",
                   name, index_name, table, table, index_name);
        } else if (driver_is_mysql(connection->driver)) {
            printf("%s: index %s of table %s is not used by this program; to drop it: DROP INDEX "
                   "\"%s\" ON \"%s\"\n",
                   name, index_name, table, index_name, table);
        } else {
            printf("%s: index %s of table %s is not used by this program; to drop it: DROP INDEX "
                   "\"%s\"\n",
                   name, index_name, table, index_name);
        }
    }
    fflush(stdout);
    cells_free(&found);
    free(names);
    free(names_text);
}

static const char *parameter_text(List *parameters, int64_t index) {
    if (parameters == NULL || index >= parameters->length) {
        return "";
    }
    String *value;
    memcpy(&value, parameters->data + index * sizeof(String *), sizeof(String *));
    return value->bytes;
}

static List *migration_failed(String **error, char *message) {
    *error = string_from_c(message);
    free(message);
    return NULL;
}

static List *migration_done(int64_t changed, const TypeInfo *info) {
    Cells cells = {0};
    return cells_list(&cells, 0, changed, info);
}

// The statements a migration's `data` block runs.
static List *migration_statement(Database *database, const char *tables, const char *statement,
                                 List *parameters, const TypeInfo *info, String **error) {
    pthread_mutex_lock(&database->migration_lock);
    Connection *connection = database->migration;
    if (connection == NULL) {
        pthread_mutex_unlock(&database->migration_lock);
        return migration_failed(error, copy_text("a migration's data block ran outside its "
                                                 "migration"));
    }
    Expected expected;
    expected_parse(&expected, tables);
    Cells cells = {0};
    int64_t columns = 0;
    int64_t changed = 0;
    char *failure = driver_execute(connection, statement, parameters, &expected, &cells,
                                   &columns, &changed);
    database_wrote(database, &expected);
    expected_free(&expected);
    pthread_mutex_unlock(&database->migration_lock);
    if (failure != NULL) {
        cells_free(&cells);
        return migration_failed(error, failure);
    }
    return cells_list(&cells, columns, changed, info);
}

// Runs one statement of a script. On MySQL, one starting with \x1c is a
// query whose rows are statements, each run in turn: what Postgres does in
// a `DO` block (dropping a key whose name the server chose).
static char *run_one(Connection *connection, const char *statement) {
    if (statement[0] != '\x1c') {
        return driver_command(connection, statement);
    }
    Cells rows = {0};
    int64_t columns = 0;
    char *failure = driver_query(connection, statement + 1, &rows, &columns);
    for (size_t index = 0; failure == NULL && index < rows.count; index++) {
        if (rows.items[index]->bytes[0] != 'n') {
            failure = driver_command(connection, rows.items[index]->bytes + 1);
        }
    }
    cells_free(&rows);
    return failure;
}

// Runs the statements of `script`, separated by \x1f, one by one. MySQL
// and MariaDB commit each change of the schema at once: when one fails,
// the message says which of the script's were applied, which a run again
// does not undo.
static char *run_each(Connection *connection, const char *script) {
    char *copy = copy_text(script);
    char **statements = NULL;
    size_t count = split_in_place(copy, '\x1f', &statements);
    char *failure = NULL;
    size_t index = 0;
    for (; index < count && failure == NULL; index++) {
        failure = run_one(connection, statements[index]);
        if (failure != NULL) {
            const char *shown = statements[index][0] == '\x1c' ? statements[index] + 1
                                                                : statements[index];
            char *message = text_format("%s (in `%s`)", failure, shown);
            free(failure);
            failure = message;
            if (driver_is_mysql(connection->driver) || driver_is_document(connection->driver)) {
                Text applied = {0};
                for (size_t done = 0; done < index; done++) {
                    const char *text = statements[done][0] == '\x1c' ? "a key dropped"
                                                                     : statements[done];
                    text_add_c(&applied, "\n  ");
                    text_add_c(&applied, text);
                }
                char *more = applied.length == 0
                                 ? text_format("%s; nothing of this migration was applied, and it is "
                                               "not recorded: fix it and run `dst migrate` again",
                                               failure)
                                 : text_format("%s\nthe database cannot undo a change of its "
                                               "schema, and these of this migration were applied:%s"
                                               "\nthe migration is not recorded: undo them, or "
                                               "take them out of the migration, then run `dst "
                                               "migrate` again",
                                               failure, applied.bytes);
                free(applied.bytes);
                free(failure);
                failure = more;
            }
        }
    }
    free(statements);
    free(copy);
    return failure;
}

// At exit: the migrations that changed a MySQL or MariaDB schema and then
// failed (in their `data` block, or recording), whose changes stay.
static void mysql_changes_said(void) {
    for (Database *database = atomic_load_explicit(&databases, memory_order_acquire);
         database != NULL; database = database->next) {
        if (database->changed_schema == NULL) {
            continue;
        }
        fprintf(stderr,
                "%s: the migration %s failed after changing the schema, which the database "
                "cannot undo; it is not recorded. These changes were applied:\n",
                database->name, database->migrating != NULL ? database->migrating : "?");
        char *copy = copy_text(database->changed_schema);
        char **statements = NULL;
        size_t count = split_in_place(copy, '\x1f', &statements);
        for (size_t index = 0; index < count; index++) {
            fprintf(stderr, "  %s\n",
                    statements[index][0] == '\x1c' ? "(a key dropped)" : statements[index]);
        }
        fprintf(stderr, "Undo them, or take them out of the migration, then run `dst migrate` "
                        "again.\n");
        free(statements);
        free(copy);
    }
}

static void mysql_changes_said_at_exit(void) {
    atexit(mysql_changes_said);
}

// The steps of applying migrations, which the code written for a database
// with migrations runs in order:
//
// - `start` (whether to report, the database's name and its migrations
//   separated by \x1f, the schema after the first migration): takes a
//   connection, and checks the migrations recorded. A database with tables
//   but no record of migrations that matches the first migration has it
//   recorded.
// - `begin` (a migration's name): begins its transaction; the number of
//   rows changed is 1 when it is to be applied, 0 when it was already.
// - `ddl` (its statements for each driver, in the order of the drivers):
//   changes the schema.
// - `end` (its name): records it and commits.
// - `finish`: gives the connection back and checks the schema.
static List *migration_command(Database *database, const char *schema, const char *command,
                               List *parameters, const TypeInfo *info, String **error) {
    const char *name = database->name;
    bool sqlite = database->driver == DRIVER_SQLITE;
    if (strcmp(command, "start") == 0) {
        database->report = strcmp(parameter_text(parameters, 0), "1") == 0;
        database->applied = 0;
        char *history = copy_text(parameter_text(parameters, 1));
        const char *first = parameter_text(parameters, 2);
        char **parts = NULL;
        size_t count = split_in_place(history, '\x1f', &parts);
        const char *short_name = parts[0];
        Connection *connection = NULL;
        char *failure = connection_take(database, NULL, &connection);
        if (failure == NULL && driver_is_mysql(database->driver)) {
            // One program applies migrations at a time (until `finish`).
            Cells locked = {0};
            int64_t columns = 0;
            failure = driver_query(connection, "SELECT GET_LOCK('destrier_migrate', 3600)", &locked,
                                   &columns);
            if (failure == NULL && (locked.count != 1 || strcmp(locked.items[0]->bytes, "i1") != 0)) {
                failure = copy_text("another program has been applying migrations for an hour");
            }
            cells_free(&locked);
            if (failure != NULL) {
                connection_give_back(database, connection, true);
                connection = NULL;
            }
        }
        if (failure == NULL) {
            database->migration = connection;
            Cells applied = {0};
            failure = migrations_applied(connection, short_name, &applied);
            const char *unknown =
                failure == NULL ? migration_unknown(&applied, parts + 1, count - 1) : NULL;
            if (unknown != NULL) {
                failure = text_format("the database has had the migration %s, which this program does "
                                      "not have: it was migrated by a newer program",
                                      unknown);
            } else if (failure == NULL && applied.count == 0 && count > 1) {
                // Tables made before there were migrations: they must be
                // what the first migration makes, which is then recorded.
                bool empty = false;
                failure = driver_compare(connection, first, name, &empty);
                if (failure != NULL) {
                    char *message = text_format(
                        "the database has tables but no record of its migrations, and they are not "
                        "what its first migration (%s) makes: %s",
                        parts[1], failure);
                    free(failure);
                    failure = message;
                } else if (!empty) {
                    char *record = migration_record(connection, short_name, parts[1]);
                    failure = driver_command(connection, migration_table_statement(connection->driver));
                    if (failure == NULL) {
                        failure = driver_command(connection, record);
                    }
                    free(record);
                    if (failure == NULL && database->report) {
                        printf("%s: recorded %s, which the database already had\n", short_name,
                               parts[1]);
                        fflush(stdout);
                    }
                }
            }
            if (failure == NULL) {
                failure = driver_command(connection, migration_table_statement(connection->driver));
            }
            cells_free(&applied);
        }
        free(parts);
        free(history);
        if (failure != NULL) {
            return migration_failed(error, failure);
        }
        return migration_done(0, info);
    }
    Connection *connection = database->migration;
    if (connection == NULL) {
        return migration_failed(error, text_format("%s: migrations were not started", name));
    }
    if (strcmp(command, "begin") == 0) {
        const char *migration = parameter_text(parameters, 0);
        free(database->migrating);
        database->migrating = copy_text(migration);
        char *failure = NULL;
        if (sqlite) {
            failure = driver_command(connection, "PRAGMA foreign_keys = OFF");
            if (failure == NULL) {
                failure = driver_command(connection, "BEGIN IMMEDIATE");
            }
        } else if (driver_is_mysql(database->driver) || driver_is_document(database->driver)) {
            // Changes of the schema commit by themselves: the transaction
            // only holds a `data` block's statements and the record. The
            // lock taken at the start keeps other programs out.
            failure = driver_command(connection, "START TRANSACTION");
        } else {
            failure = driver_command(connection, "BEGIN");
            // One program applies migrations at a time.
            if (failure == NULL) {
                failure = driver_command(connection, "SELECT pg_advisory_xact_lock(7268391)");
            }
        }
        if (failure != NULL) {
            return migration_failed(error, failure);
        }
        Cells applied = {0};
        Text query = {0};
        char *history = schema_section(schema, SECTION_HISTORY);
        char *separator = strchr(history, '\x1f');
        if (separator != NULL) {
            *separator = '\0';
        }
        char *quoted_name = sql_text(migration);
        char *quoted_database = sql_text(history);
        free(history);
        text_add_c(&query, "SELECT count(*) FROM " MIGRATION_TABLE " WHERE \"database\" = ");
        text_add_c(&query, quoted_database);
        text_add_c(&query, " AND \"name\" = ");
        text_add_c(&query, quoted_name);
        free(quoted_name);
        free(quoted_database);
        int64_t columns = 0;
        failure = driver_query(connection, query.bytes, &applied, &columns);
        free(query.bytes);
        if (failure != NULL) {
            return migration_failed(error, failure);
        }
        bool done = applied.count == 1 && strcmp(applied.items[0]->bytes, "i0") != 0;
        cells_free(&applied);
        if (done) {
            failure = driver_command(connection, "COMMIT");
            if (failure == NULL && sqlite) {
                failure = driver_command(connection, "PRAGMA foreign_keys = ON");
            }
            if (failure != NULL) {
                return migration_failed(error, failure);
            }
            return migration_done(0, info);
        }
        return migration_done(1, info);
    }
    if (strcmp(command, "ddl") == 0) {
        const char *script = parameter_text(parameters, database->driver);
        char *failure = run_each(connection, script);
        if (failure != NULL) {
            return migration_failed(error, failure);
        }
        if (driver_is_mysql(database->driver) || driver_is_document(database->driver)) {
            free(database->changed_schema);
            database->changed_schema = copy_text(script);
            static pthread_once_t registered = PTHREAD_ONCE_INIT;
            pthread_once(&registered, mysql_changes_said_at_exit);
        }
        return migration_done(0, info);
    }
    if (strcmp(command, "end") == 0) {
        const char *migration = parameter_text(parameters, 0);
        char *history = schema_section(schema, SECTION_HISTORY);
        char *separator = strchr(history, '\x1f');
        if (separator != NULL) {
            *separator = '\0';
        }
        char *record = migration_record(connection, history, migration);
        char *failure = driver_command(connection, record);
        free(record);
        if (failure == NULL && sqlite) {
            // With references unchecked while tables were rebuilt: is every
            // reference still to a row that exists?
            Cells problems = {0};
            int64_t columns = 0;
            failure = driver_query(connection, "PRAGMA foreign_key_check", &problems, &columns);
            if (failure == NULL && problems.count > 0) {
                failure = text_format("after the migration %s, table %s has a row (id %s) that "
                                      "refers to a missing row of %s",
                                      migration, problems.items[0]->bytes + 1,
                                      problems.count > 1 ? problems.items[1]->bytes + 1 : "?",
                                      problems.count > 2 ? problems.items[2]->bytes + 1 : "?");
            }
            cells_free(&problems);
        }
        if (failure == NULL) {
            failure = driver_command(connection, "COMMIT");
        }
        if (failure == NULL && sqlite) {
            failure = driver_command(connection, "PRAGMA foreign_keys = ON");
        }
        if (failure == NULL) {
            free(database->changed_schema);
            database->changed_schema = NULL;
            database->applied++;
            if (database->report) {
                printf("%s: applied %s\n", history, migration);
                fflush(stdout);
            }
        }
        free(history);
        if (failure != NULL) {
            return migration_failed(error, failure);
        }
        return migration_done(0, info);
    }
    if (strcmp(command, "finish") == 0) {
        database->migration = NULL;
        if (driver_is_mysql(database->driver)) {
            free(driver_command(connection, "DO RELEASE_LOCK('destrier_migrate')"));
        }
        connection_give_back(database, connection, false);
        // The schema must now be the declared one.
        Connection *checked = NULL;
        char *failure = connection_take(database, schema, &checked);
        if (failure != NULL) {
            return migration_failed(error, failure);
        }
        char *history = schema_section(schema, SECTION_HISTORY);
        char *separator = strchr(history, '\x1f');
        if (separator != NULL) {
            *separator = '\0';
        }
        if (database->report && database->applied == 0) {
            printf("%s: up to date\n", history);
            fflush(stdout);
        }
        if (database->report) {
            indexes_unused(checked, schema, history);
        }
        free(history);
        connection_give_back(database, checked, false);
        return migration_done(0, info);
    }
    return migration_failed(error, text_format("unknown migration step %s", command));
}

#include "mysql.c"
#include "mongo.c"
