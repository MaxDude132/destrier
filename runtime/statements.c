// The statements of the databases kept in Redis, read by the program.
// Included from sql.c, for the driver of redis_tables.c.
//
// Redis runs no SQL, so its driver runs the statements itself: they are the
// same small, fixed SQL the compiler writes for every database
// (src/sql/query.rs) and the running program puts together (conditions
// chained with `filter`, lists, limits). This file reads that SQL into a
// tree, once per text (kept, as prepared statements are), and reads the
// description of the schema the `redis` backend writes, which says what SQL
// databases check themselves: references, defaults, unique keys.

// ----- Values -----------------------------------------------------------------------------

// The value of `$number`, or NULL when none is given.
static String *statement_parameter(List *parameters, int64_t number) {
    if (parameters == NULL || number < 1 || number > parameters->length) {
        return NULL;
    }
    String *value;
    memcpy(&value, parameters->data + (size_t)(number - 1) * sizeof(String *),
           sizeof(String *));
    return value;
}

// A Float as text that always reads back as one (`2.0`).
static void real_text(Text *out, double number) {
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

static int64_t milliseconds_now(void) {
    struct timespec now;
    clock_gettime(CLOCK_REALTIME, &now);
    return (int64_t)now.tv_sec * 1000 + now.tv_nsec / 1000000;
}

// The text of the JSON string at `at`, unescaped.
static void json_text_read(const char *at, Text *out) {
    at++;
    while (*at != '"' && *at != '\0') {
        if (*at != '\\') {
            text_add(out, at++, 1);
            continue;
        }
        at++;
        char escaped = *at++;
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
                char digit = *at++;
                code = code * 16 + (unsigned)(isdigit((unsigned char)digit) ? digit - '0'
                                                : (tolower((unsigned char)digit) - 'a' + 10));
            }
            if (code >= 0xD800 && code < 0xDC00 && at[0] == '\\' && at[1] == 'u') {
                unsigned low = 0;
                at += 2;
                for (int index = 0; index < 4; index++) {
                    char digit = *at++;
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
}

// A default, written as JSON by the compiler (a text, a number, `true`,
// `false` or `null`), as a value of the program.
static String *json_default(const char *json) {
    if (json[0] == '"') {
        Text text = {0};
        json_text_read(json, &text);
        String *value = tagged('t', text.bytes != NULL ? text.bytes : "", text.length);
        free(text.bytes);
        return value;
    }
    if (strcmp(json, "true") == 0 || strcmp(json, "false") == 0) {
        return tagged_c('b', json[0] == 't' ? "1" : "0");
    }
    if (strcmp(json, "null") == 0) {
        return tagged_c('n', "");
    }
    if (strpbrk(json, ".eE") == NULL) {
        return tagged_c('i', json);
    }
    Text text = {0};
    real_text(&text, strtod(json, NULL));
    String *value = tagged_c('r', text.bytes);
    free(text.bytes);
    return value;
}

// ----- The schema's description -----------------------------------------------------------
//
// The `redis` backend describes the schema for this driver in lines that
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

typedef struct SchemaMeta {
    MetaTable *tables;
    size_t count;
} SchemaMeta;

static SchemaMeta *schema_meta_parse(const char *text) {
    SchemaMeta *meta = allocate_bytes(sizeof(SchemaMeta));
    memset(meta, 0, sizeof(SchemaMeta));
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
static MetaTable *meta_table(SchemaMeta *meta, const char *name) {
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

static void schema_meta_set(Database *database, const char *text) {
    atomic_store_explicit(&database->schema_meta, schema_meta_parse(text), memory_order_release);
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

// Runs each of `script`'s statements, separated by `separator`.
static char *script_run(Connection *connection, const char *script, const char *separator) {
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
        lexer->failure = text_format("Redis cannot run this statement: %s near `%.30s`", what,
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
            // Null is put first going up and last going down, as the
            // statements ask for.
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
        // The lock of an atomic block running again (see redis_tables.c).
        parsed->kind = S_TRANSACTION;
        parsed->action = take_word(&lexer, "LOCK") ? 'K' : 'U';
        lexer.kind = 'e';
    } else {
        sql_fail(&lexer, "only SELECT, INSERT, UPDATE and DELETE run on Redis");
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

// ----- What a statement reads -------------------------------------------------------------

static bool is_aggregate(Node *node) {
    return node->kind == N_CALL &&
           (strcmp(node->name, "count") == 0 || strcmp(node->name, "min") == 0 ||
            strcmp(node->name, "max") == 0 || strcmp(node->name, "sum") == 0 ||
            strcmp(node->name, "avg") == 0);
}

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
