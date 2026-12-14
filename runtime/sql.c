// ----- Library: SQL databases ----------------------------------------------
//
// Included at the end of runtime.c (with MURMUR_SQL defined) in programs that
// use the `sql` module. SQLite comes from the bundled amalgamation
// (runtime/sqlite), compiled once into the archive `mur` links in; Postgres
// is spoken to over its wire protocol, written here.
//
// Generated code runs every statement through `murmur_sql_run`, giving the
// database's name and location, its schema (the statements that create it,
// for each kind of database), the tables the compiler worked out that the
// statement may touch, the statement, and its parameters.
//
// Values cross between Murmur and here as text with a one-letter tag: `n`
// none, `i42` an Int, `r1.5` a Float, `ttext` a String, `b1` a Bool. A
// result is a flat list: the number of columns, the number of rows changed,
// the number of rows, then every cell, row after row.

#include <ctype.h>
#include <netdb.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <pthread.h>
#include <stdarg.h>
#include <sys/socket.h>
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

// The cells of a result, gathered before they become a Murmur list.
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
    String *string = murmur_allocate((int64_t)sizeof(String) + (int64_t)length + 2, NULL);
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
        murmur_release(cells->items[index]);
    }
    free(cells->items);
    cells->items = NULL;
    cells->count = cells->capacity = 0;
}

static List *cells_list(Cells *cells, int64_t columns, int64_t changed, const TypeInfo *info) {
    int64_t rows = columns > 0 ? (int64_t)cells->count / columns : 0;
    List *list = murmur_list_new(info, (int64_t)cells->count + 3);
    int64_t header[3] = {columns, changed, rows};
    for (int index = 0; index < 3; index++) {
        char number[32];
        snprintf(number, sizeof number, "%" PRId64, header[index]);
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
// write, triggers, cascades and views included.
typedef struct Expected {
    char **names;
    bool *writes;
    size_t count;
    // The first table touched that was not expected, for the error.
    char *unexpected;
    bool unexpected_write;
} Expected;

static Expected expected_parse(const char *tables) {
    Expected expected = {0};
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
            size_t length = (size_t)(colon > cursor ? colon - cursor : end - cursor);
            expected.names = realloc(expected.names, (expected.count + 1) * sizeof(char *));
            expected.writes = realloc(expected.writes, (expected.count + 1) * sizeof(bool));
            if (expected.names == NULL || expected.writes == NULL) {
                out_of_memory();
            }
            char *name = allocate_bytes(length + 1);
            memcpy(name, cursor, length);
            name[length] = '\0';
            expected.names[expected.count] = name;
            expected.writes[expected.count] = colon > cursor && colon[1] == 'w';
            expected.count++;
        }
        cursor = end;
    }
    return expected;
}

static void expected_free(Expected *expected) {
    for (size_t index = 0; index < expected->count; index++) {
        free(expected->names[index]);
    }
    free(expected->names);
    free(expected->writes);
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

enum { DRIVER_SQLITE, DRIVER_POSTGRES };

typedef struct Connection {
    int driver;
    void *handle;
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
    // `:memory:` SQLite databases live in one connection, used in turn.
    bool single;
    bool single_busy;
    pthread_cond_t single_free;
    Connection *idle;
    // How many statements of this program wrote each table, so that rows
    // fetched ahead for a loop are fetched again once their table changed.
    char **version_tables;
    int64_t *versions;
    size_t version_count;
    struct Database *next;
} Database;

static pthread_mutex_t databases_lock = PTHREAD_MUTEX_INITIALIZER;
static Database *databases = NULL;

static Database *database_for(const char *name, const char *driver, const char *address) {
    pthread_mutex_lock(&databases_lock);
    Database *database = databases;
    while (database != NULL && strcmp(database->name, name) != 0) {
        database = database->next;
    }
    if (database == NULL) {
        database = allocate_bytes(sizeof(Database));
        memset(database, 0, sizeof(Database));
        database->name = copy_text(name);
        database->driver = strcmp(driver, "postgres") == 0 ? DRIVER_POSTGRES : DRIVER_SQLITE;
        database->address = copy_text(address);
        database->single =
            database->driver == DRIVER_SQLITE && strcmp(address, ":memory:") == 0;
        pthread_mutex_init(&database->lock, NULL);
        pthread_cond_init(&database->single_free, NULL);
        database->next = databases;
        databases = database;
    }
    pthread_mutex_unlock(&databases_lock);
    return database;
}

// Counts a write to each table the statement may write.
static void database_wrote(Database *database, Expected *expected) {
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
static char *sqlite_ready(Connection *connection, const char *schema, const char *name);
static char *postgres_connect(Database *database, Connection *connection);
static void postgres_disconnect(Connection *connection);
static char *postgres_execute(Connection *connection, const char *statement, List *parameters,
                              Expected *expected, Cells *cells, int64_t *columns,
                              int64_t *changed);
static char *postgres_ready(Connection *connection, const char *schema, const char *name);

static char *driver_execute(Connection *connection, const char *statement, List *parameters,
                            Expected *expected, Cells *cells, int64_t *columns,
                            int64_t *changed) {
    if (connection->driver == DRIVER_SQLITE) {
        return sqlite_execute(connection, statement, parameters, expected, cells, columns,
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
    } else {
        postgres_disconnect(connection);
    }
    free(connection);
}

// Takes a connection from the pool, opening one if none is idle, and sets
// up or checks the schema on first use.
static char *connection_take(Database *database, const char *schema, Connection **out) {
    pthread_mutex_lock(&database->lock);
    if (database->single) {
        while (database->single_busy) {
            pthread_cond_wait(&database->single_free, &database->lock);
        }
        database->single_busy = true;
    }
    Connection *connection = database->idle;
    if (connection != NULL) {
        database->idle = connection->next;
    }
    bool ready = database->ready;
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
        error = database->driver == DRIVER_SQLITE ? sqlite_connect(database, connection)
                                                  : postgres_connect(database, connection);
        if (error != NULL) {
            free(connection);
            connection = NULL;
        }
    }
    if (!ready) {
        if (error == NULL) {
            error = database->driver == DRIVER_SQLITE
                        ? sqlite_ready(connection, schema, database->name)
                        : postgres_ready(connection, schema, database->name);
            if (error == NULL) {
                database->ready = true;
            }
        }
        pthread_mutex_unlock(&database->lock);
    }
    if (error != NULL) {
        if (connection != NULL) {
            connection_close(connection);
        }
        if (database->single) {
            pthread_mutex_lock(&database->lock);
            database->single_busy = false;
            pthread_cond_signal(&database->single_free);
            pthread_mutex_unlock(&database->lock);
        }
        return error;
    }
    *out = connection;
    return NULL;
}

static void connection_give_back(Database *database, Connection *connection, bool broken) {
    pthread_mutex_lock(&database->lock);
    if (broken && !database->single) {
        pthread_mutex_unlock(&database->lock);
        connection_close(connection);
        return;
    }
    connection->next = database->idle;
    database->idle = connection;
    if (database->single) {
        database->single_busy = false;
        pthread_cond_signal(&database->single_free);
    }
    pthread_mutex_unlock(&database->lock);
}

// ----- Transactions of atomic groups -----------------------------------------------

typedef struct Transaction {
    Database *database;
    Connection *connection;
    // 0 for the transaction itself, in the outermost group; the number of
    // the savepoint for a group inside it.
    int savepoint;
    struct Transaction *next;
} Transaction;

static _Atomic int savepoint_count = 0;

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
        char *error = connection_take(database, schema, &connection);
        if (error != NULL) {
            return error;
        }
        const char *begin =
            database->driver == DRIVER_SQLITE ? "BEGIN IMMEDIATE" : "BEGIN";
        error = driver_command(connection, begin);
        if (error != NULL) {
            connection_give_back(database, connection, true);
            return error;
        }
        Transaction *transaction = allocate_bytes(sizeof(Transaction));
        *transaction = (Transaction){database, connection, 0, chain[first]->transactions};
        chain[first]->transactions = transaction;
        first--;
    }
    for (int index = first; index >= 0; index--) {
        int number = ++savepoint_count;
        char statement[64];
        snprintf(statement, sizeof statement, "SAVEPOINT murmur_%d", number);
        char *error = driver_command(connection, statement);
        if (error != NULL) {
            return error;
        }
        Transaction *transaction = allocate_bytes(sizeof(Transaction));
        *transaction = (Transaction){database, connection, number, chain[index]->transactions};
        chain[index]->transactions = transaction;
    }
    *out = connection;
    return NULL;
}

static void sql_group_commit(Group *group) {
    Transaction *transaction = group->transactions;
    group->transactions = NULL;
    while (transaction != NULL) {
        Transaction *next = transaction->next;
        char statement[64];
        if (transaction->savepoint != 0) {
            snprintf(statement, sizeof statement, "RELEASE SAVEPOINT murmur_%d",
                     transaction->savepoint);
        } else {
            snprintf(statement, sizeof statement, "COMMIT");
        }
        char *error = driver_command(transaction->connection, statement);
        if (error != NULL) {
            char *message = text_format("an atomic group could not commit its transaction on "
                                        "%s: %s",
                                        transaction->database->name, error);
            free(error);
            if (transaction->savepoint == 0) {
                driver_command(transaction->connection, "ROLLBACK");
                connection_give_back(transaction->database, transaction->connection, true);
            }
            free(transaction);
            raise_panic(message);
        }
        if (transaction->savepoint == 0) {
            connection_give_back(transaction->database, transaction->connection, false);
        }
        free(transaction);
        transaction = next;
    }
}

static void sql_group_abort(Group *group) {
    Transaction *transaction = group->transactions;
    group->transactions = NULL;
    while (transaction != NULL) {
        Transaction *next = transaction->next;
        if (transaction->savepoint != 0) {
            char statement[96];
            snprintf(statement, sizeof statement, "ROLLBACK TO SAVEPOINT murmur_%d",
                     transaction->savepoint);
            free(driver_command(transaction->connection, statement));
            snprintf(statement, sizeof statement, "RELEASE SAVEPOINT murmur_%d",
                     transaction->savepoint);
            free(driver_command(transaction->connection, statement));
        } else {
            char *error = driver_command(transaction->connection, "ROLLBACK");
            connection_give_back(transaction->database, transaction->connection, error != NULL);
            free(error);
        }
        free(transaction);
        transaction = next;
    }
}

// ----- Running a statement ----------------------------------------------------------

// Runs `statement` on the database `name`, which lives at `address`. On
// failure returns NULL and sets `*error`.
List *murmur_sql_run(String *name, String *driver, String *address, String *schema,
                     String *tables, String *statement, List *parameters, const TypeInfo *info,
                     String **error) {
    Database *database = database_for(name->bytes, driver->bytes, address->bytes);
    // The empty statement asks how often the tables were written.
    if (statement->length == 0) {
        Expected expected = expected_parse(tables->bytes);
        char number[32];
        snprintf(number, sizeof number, "%" PRId64, database_version(database, &expected));
        expected_free(&expected);
        Cells cells = {0};
        cells_add(&cells, tagged('i', number, strlen(number)));
        return cells_list(&cells, 1, 0, info);
    }
    // `MURMUR_SQL_LOG=1` prints each statement to stderr as it runs.
    static int log_statements = -1;
    if (log_statements < 0) {
        const char *setting = getenv("MURMUR_SQL_LOG");
        log_statements = setting != NULL && strcmp(setting, "1") == 0;
    }
    if (log_statements) {
        fprintf(stderr, "sql %s: %s\n", name->bytes, statement->bytes);
    }
    bool grouped = current_group != NULL;
    Connection *connection = NULL;
    char *failure = grouped ? group_connection(database, schema->bytes, &connection)
                            : connection_take(database, schema->bytes, &connection);
    if (failure != NULL) {
        *error = string_from_c(failure);
        free(failure);
        return NULL;
    }
    Expected expected = expected_parse(tables->bytes);
    Cells cells = {0};
    int64_t columns = 0;
    int64_t changed = 0;
    failure = driver_execute(connection, statement->bytes, parameters, &expected, &cells,
                             &columns, &changed);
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

static char *sqlite_connect(Database *database, Connection *connection) {
    sqlite3 *db = NULL;
    int flags = SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE | SQLITE_OPEN_NOMUTEX;
    if (sqlite3_open_v2(database->address, &db, flags, NULL) != SQLITE_OK) {
        char *message = text_format("cannot open %s: %s", database->address,
                                    db != NULL ? sqlite3_errmsg(db) : "out of memory");
        sqlite3_close_v2(db);
        return message;
    }
    sqlite3_busy_timeout(db, 30000);
    const char *setup = database->single ? "PRAGMA foreign_keys = ON"
                                         : "PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON";
    char *error = NULL;
    if (sqlite3_exec(db, setup, NULL, NULL, &error) != SQLITE_OK) {
        char *message = text_format("cannot set up %s: %s", database->address,
                                    error != NULL ? error : sqlite3_errmsg(db));
        sqlite3_free(error);
        sqlite3_close_v2(db);
        return message;
    }
    connection->handle = db;
    return NULL;
}

static void sqlite_disconnect(Connection *connection) {
    sqlite3_close_v2(connection->handle);
}

static int sqlite_authorize(void *argument, int action, const char *first, const char *second,
                            const char *database, const char *trigger) {
    (void)second;
    (void)database;
    (void)trigger;
    Expected *expected = argument;
    if (first == NULL || strncmp(first, "sqlite_", 7) == 0) {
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

static char *sqlite_execute(Connection *connection, const char *statement, List *parameters,
                            Expected *expected, Cells *cells, int64_t *columns,
                            int64_t *changed) {
    sqlite3 *db = connection->handle;
    sqlite3_stmt *prepared = NULL;
    const char *tail = NULL;
    if (expected != NULL) {
        sqlite3_set_authorizer(db, sqlite_authorize, expected);
    }
    int result = sqlite3_prepare_v2(db, statement, -1, &prepared, &tail);
    if (expected != NULL) {
        sqlite3_set_authorizer(db, NULL, NULL);
    }
    if (result != SQLITE_OK) {
        if (expected != NULL && expected->unexpected != NULL) {
            return unexpected_message(expected);
        }
        return sqlite_failure(db);
    }
    if (prepared == NULL) {
        return NULL;  // nothing but space or comments
    }
    char *error = sqlite_bind(db, prepared, parameters);
    if (error != NULL) {
        sqlite3_finalize(prepared);
        return error;
    }
    *columns = sqlite3_column_count(prepared);
    char number[64];
    while ((result = sqlite3_step(prepared)) == SQLITE_ROW) {
        for (int column = 0; column < *columns; column++) {
            switch (sqlite3_column_type(prepared, column)) {
            case SQLITE_INTEGER:
                snprintf(number, sizeof number, "%lld", sqlite3_column_int64(prepared, column));
                cells_add(cells, tagged_c('i', number));
                break;
            case SQLITE_FLOAT:
                snprintf(number, sizeof number, "%.17g", sqlite3_column_double(prepared, column));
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
    if (result != SQLITE_DONE) {
        error = sqlite_failure(db);
        sqlite3_finalize(prepared);
        return error;
    }
    *changed = sqlite3_changes64(db);
    sqlite3_finalize(prepared);
    return NULL;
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

static char *sqlite_ready(Connection *connection, const char *schema, const char *name) {
    sqlite3 *db = connection->handle;
    Master master = {0};
    char *error = NULL;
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
    char *section = schema_section(schema, 0);
    char **statements = NULL;
    size_t count = split_in_place(section, '\x1f', &statements);
    char *failure = NULL;
    if (master.count == 0) {
        // An empty database: create everything, all or nothing.
        Text script = {0};
        text_add_c(&script, "BEGIN IMMEDIATE;\n");
        for (size_t index = 0; index < count; index++) {
            text_add_c(&script, statements[index]);
            text_add_c(&script, ";\n");
        }
        text_add_c(&script, "COMMIT;");
        if (sqlite3_exec(db, script.bytes, NULL, NULL, &error) != SQLITE_OK) {
            failure = text_format("cannot create the tables of %s: %s", name,
                                  error != NULL ? error : sqlite3_errmsg(db));
            sqlite3_free(error);
            sqlite3_exec(db, "ROLLBACK", NULL, NULL, NULL);
        }
        free(script.bytes);
    } else {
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
                    "the database does not match the schema declared for %s: it has no %s",
                    name, statements[index]);
            }
        }
        // No trigger of its own on the declared tables.
        for (size_t row = 0; row < master.count && failure == NULL; row++) {
            if (strcmp(master.rows[row].type, "trigger") != 0) {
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
    }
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

typedef struct MurmurTls MurmurTls;
MurmurTls *murmur_tls_start(int socket, const char *host, int verify, const char *root_file,
                            char **error);
int murmur_tls_send(MurmurTls *tls, const unsigned char *bytes, size_t length);
long murmur_tls_receive(MurmurTls *tls, unsigned char *bytes, size_t length);
void murmur_tls_end(MurmurTls *tls);
int murmur_random_bytes(unsigned char *out, size_t length);
void murmur_sha256(const unsigned char *input, size_t length, unsigned char out[32]);
void murmur_hmac_sha256(const unsigned char *key, size_t key_length, const unsigned char *input,
                        size_t length, unsigned char out[32]);
int murmur_pbkdf2_sha256(const unsigned char *password, size_t password_length,
                         const unsigned char *salt, size_t salt_length, unsigned iterations,
                         unsigned char out[32]);
void murmur_md5(const unsigned char *input, size_t length, unsigned char out[16]);

typedef struct Postgres {
    int socket;
    MurmurTls *tls;
    // Received bytes not yet read.
    unsigned char *received;
    size_t received_start;
    size_t received_end;
    size_t received_capacity;
    // The messages being written, sent together.
    Text out;
    size_t message_start;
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
        return murmur_tls_send(postgres->tls, bytes, length) == 0;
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
            got = murmur_tls_receive(postgres->tls, into, room);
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
        } else if (field == 'C' && code != NULL) {
            snprintf(code, 6, "%s", value);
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
    if (murmur_random_bytes(random, sizeof random) != 0) {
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
    if (murmur_pbkdf2_sha256((const unsigned char *)password, strlen(password), salt,
                             (size_t)salt_length, (unsigned)iterations, salted) != 0) {
        failure = copy_text("cannot hash the password");
        goto done;
    }
    unsigned char client_key[32];
    unsigned char stored_key[32];
    unsigned char signature[32];
    unsigned char proof[32];
    murmur_hmac_sha256(salted, 32, (const unsigned char *)"Client Key", 10, client_key);
    murmur_sha256(client_key, 32, stored_key);
    final_bare = text_format("c=biws,r=%s", server_nonce);
    auth = text_format("%s,%s,%s", first_bare, server_first, final_bare);
    murmur_hmac_sha256(stored_key, 32, (const unsigned char *)auth, strlen(auth), signature);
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
    murmur_hmac_sha256(salted, 32, (const unsigned char *)"Server Key", 10, server_key);
    murmur_hmac_sha256(server_key, 32, (const unsigned char *)auth, strlen(auth), expected);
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
    out_text(postgres, "application_name");
    out_text(postgres, "murmur");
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
            murmur_md5((const unsigned char *)inner, strlen(inner), digest);
            free(inner);
            hex_digest(digest, 16, inner_hex);
            unsigned char salted[36];
            memcpy(salted, inner_hex, 32);
            memcpy(salted + 32, body + 4, 4);
            murmur_md5(salted, 36, digest);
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
            return text_format("Postgres asks for a sign-in method Murmur does not support "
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
    murmur_tls_end(postgres->tls);
    if (postgres->socket >= 0) {
        close(postgres->socket);
    }
    free(postgres->received);
    free(postgres->out.bytes);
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
                murmur_tls_start(fd, address.host, verify, address.sslrootcert, &failure);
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
            if (failure == NULL && code != NULL) {
                code[0] = '\0';
            }
            return failure != NULL ? failure : copy_text("");
        default:  // ParseComplete, BindComplete, NoData, notices
            break;
        }
    }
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
        out_text(postgres, statement);
        message_end(postgres);
    } else {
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

static char *postgres_execute(Connection *connection, const char *statement, List *parameters,
                              Expected *expected, Cells *cells, int64_t *columns,
                              int64_t *changed) {
    (void)expected;  // the schema was checked when connecting
    Postgres *postgres = connection->handle;
    char code[6];
    char *failure = postgres_run(postgres, statement, parameters, false, cells, columns, changed,
                                 code, &connection->broken);
    // A parameter whose type the server cannot infer (`SELECT $1`): again,
    // with the types of the values.
    if (failure != NULL && !connection->broken && strcmp(code, "42P18") == 0) {
        free(failure);
        cells_free(cells);
        failure = postgres_run(postgres, statement, parameters, true, cells, columns, changed,
                               code, &connection->broken);
    }
    return failure;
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

static char *postgres_ready(Connection *connection, const char *schema, const char *name) {
    char *creation = schema_section(schema, 1);
    char *check = schema_section(schema, 2);
    char *expected = schema_section(schema, 3);
    Cells cells = {0};
    int64_t columns = 0;
    int64_t changed = 0;
    List none = {0};
    char *failure = postgres_execute(connection, check, &none, NULL, &cells, &columns, &changed);
    if (failure == NULL && (cells.count != 2 || cells.items[0]->bytes[0] != 'i')) {
        failure = copy_text("cannot read the schema of the database");
    }
    if (failure != NULL) {
        char *message = text_format("cannot read the schema of %s: %s", name, failure);
        free(failure);
        failure = message;
    } else if (strtoll(cells.items[0]->bytes + 1, NULL, 10) == 0) {
        // None of the tables exists: create everything, all or nothing.
        Text script = {0};
        text_add_c(&script, "BEGIN;\n");
        char **statements = NULL;
        size_t count = split_in_place(creation, '\x1f', &statements);
        for (size_t index = 0; index < count; index++) {
            text_add_c(&script, statements[index]);
            text_add_c(&script, ";\n");
        }
        free(statements);
        text_add_c(&script, "COMMIT;");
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
    free(creation);
    free(check);
    free(expected);
    return failure;
}
