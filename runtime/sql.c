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

#include <stdarg.h>
#include <pthread.h>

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
        connection_give_back(database, connection, false);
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

static char *postgres_connect(Database *database, Connection *connection) {
    (void)database;
    (void)connection;
    return copy_text("Postgres is not supported yet");
}

static void postgres_disconnect(Connection *connection) {
    (void)connection;
}

static char *postgres_execute(Connection *connection, const char *statement, List *parameters,
                              Expected *expected, Cells *cells, int64_t *columns,
                              int64_t *changed) {
    (void)connection;
    (void)statement;
    (void)parameters;
    (void)expected;
    (void)cells;
    (void)columns;
    (void)changed;
    return copy_text("Postgres is not supported yet");
}

static char *postgres_ready(Connection *connection, const char *schema, const char *name) {
    (void)connection;
    (void)schema;
    (void)name;
    return copy_text("Postgres is not supported yet");
}
