// ----- MySQL and MariaDB ------------------------------------------------------------------
//
// Included by sql.c. Both servers speak the same client/server protocol:
// sign-in (mysql_native_password, or caching_sha2_password with its RSA or
// TLS full exchange), then commands as COM_QUERY (text results, several
// statements at once) and statements with parameters as prepared statements
// (COM_STMT_PREPARE once per connection, then COM_STMT_EXECUTE with binary
// rows). Every session is set up as ANSI (double-quoted names, `||`),
// standard string literals (no backslash escapes), strict, in UTC, with
// exact (binary) text comparison, so that the SQL the compiler writes for
// them reads as on the other databases.

void destrier_sha1(const unsigned char *input, size_t length, unsigned char out[20]);
long destrier_rsa_oaep_encrypt(const char *pem, const unsigned char *input, size_t length,
                               unsigned char *out, size_t room);

#define MYSQL_SESSION                                                                          \
    "SET SESSION sql_mode = 'ANSI,NO_BACKSLASH_ESCAPES,STRICT_ALL_TABLES,NO_ZERO_DATE,"          \
    "NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION', time_zone = '+00:00', " \
    "group_concat_max_len = 16777216, NAMES utf8mb4 COLLATE utf8mb4_bin"

// Capabilities this client asks for.
#define MY_LONG_PASSWORD 0x1u
#define MY_FOUND_ROWS 0x2u
#define MY_LONG_FLAG 0x4u
#define MY_CONNECT_WITH_DB 0x8u
#define MY_PROTOCOL_41 0x200u
#define MY_SSL 0x800u
#define MY_TRANSACTIONS 0x2000u
#define MY_SECURE_CONNECTION 0x8000u
#define MY_MULTI_STATEMENTS 0x10000u
#define MY_MULTI_RESULTS 0x20000u
#define MY_PS_MULTI_RESULTS 0x40000u
#define MY_PLUGIN_AUTH 0x80000u
#define MY_PLUGIN_AUTH_LENENC 0x200000u

#define MY_MORE_RESULTS 0x8u

// A statement prepared on a connection, kept for its next run.
typedef struct MyPrepared {
    // The text as the program gives it (`$1` or `?` places), and the
    // number of the program's value each `?` sent to the server takes.
    char *text;
    int64_t *places;
    uint32_t id;
    uint16_t parameters;
    uint16_t columns;
    struct MyPrepared *next;
} MyPrepared;

#define MY_PREPARED_KEEP 256

typedef struct Mysql {
    int socket;
    DestrierTls *tls;
    unsigned char *received;
    size_t received_start;
    size_t received_end;
    size_t received_capacity;
    // The packet being written.
    Text out;
    uint8_t sequence;
    // The payload of the last packet read (several joined when the server
    // split a long one), valid until the next read.
    unsigned char *packet;
    size_t packet_length;
    size_t packet_capacity;
    bool mariadb;
    char *version;
    MyPrepared *prepared;
    size_t prepared_count;
} Mysql;

// ----- Where: the URL ---------------------------------------------------------------

typedef struct MyAddress {
    char *user;
    char *password;
    char *host;
    char *port;
    char *name;
    char *socket_path;
    char *ssl_mode;
    char *ssl_ca;
} MyAddress;

static void my_address_free(MyAddress *address) {
    free(address->user);
    free(address->password);
    free(address->host);
    free(address->port);
    free(address->name);
    free(address->socket_path);
    free(address->ssl_mode);
    free(address->ssl_ca);
}

static bool my_key_is(const char *key, size_t length, const char *wanted) {
    return strlen(wanted) == length && strncasecmp(key, wanted, length) == 0;
}

// `mysql://user:password@host:port/name?ssl-mode=REQUIRED&ssl-ca=path`
// (`mariadb://` the same); every part may be left out. `?socket=/path` or
// a host that is a path connects through the server's local socket.
static char *my_address_parse(const char *url, MyAddress *address) {
    memset(address, 0, sizeof(MyAddress));
    const char *cursor = url;
    if (strncmp(cursor, "mysql://", 8) == 0) {
        cursor += 8;
    } else if (strncmp(cursor, "mariadb://", 10) == 0) {
        cursor += 10;
    } else {
        return text_format("the URL %s does not start with mysql:// or mariadb://", url);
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
    const char *host_end = end;
    if (*cursor == '[') {
        const char *close = memchr(cursor, ']', (size_t)(end - cursor));
        if (close == NULL) {
            return text_format("the URL %s has a `[` with no `]`", url);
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
                if (my_key_is(cursor, key_length, "ssl-mode") ||
                    my_key_is(cursor, key_length, "sslmode") ||
                    my_key_is(cursor, key_length, "ssl_mode")) {
                    address_set(&address->ssl_mode, value);
                } else if (my_key_is(cursor, key_length, "ssl-ca") ||
                           my_key_is(cursor, key_length, "sslrootcert") ||
                           my_key_is(cursor, key_length, "ssl_ca")) {
                    address_set(&address->ssl_ca, value);
                } else if (my_key_is(cursor, key_length, "socket")) {
                    address_set(&address->socket_path, value);
                } else if (my_key_is(cursor, key_length, "user")) {
                    address_set(&address->user, value);
                } else if (my_key_is(cursor, key_length, "password")) {
                    address_set(&address->password, value);
                } else {
                    free(value);  // charset, connect timeout and the like
                }
            }
            cursor += length;
            if (*cursor == '&') {
                cursor++;
            }
        }
    }
    if (address->host != NULL && address->host[0] == '/') {
        address_set(&address->socket_path, address->host);
        address->host = NULL;
    }
    if (address->user == NULL) {
        const char *user = getenv("USER");
        address->user = copy_text(user != NULL ? user : "root");
    }
    if (address->password == NULL) {
        address->password = copy_text(getenv("MYSQL_PWD") != NULL ? getenv("MYSQL_PWD") : "");
    }
    if (address->host == NULL) {
        address->host = copy_text("localhost");
    }
    if (address->port == NULL) {
        address->port = copy_text("3306");
    }
    if (address->ssl_mode == NULL) {
        address->ssl_mode = copy_text("preferred");
    }
    return NULL;
}

// ----- Bytes in and out ----------------------------------------------------------------

static bool my_send_bytes(Mysql *mysql, const unsigned char *bytes, size_t length) {
    if (mysql->tls != NULL) {
        return destrier_tls_send(mysql->tls, bytes, length) == 0;
    }
    while (length > 0) {
        ssize_t sent = send(mysql->socket, bytes, length, MSG_NOSIGNAL);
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

static bool my_fill(Mysql *mysql, size_t wanted) {
    while (mysql->received_end - mysql->received_start < wanted) {
        if (mysql->received_start > 0) {
            memmove(mysql->received, mysql->received + mysql->received_start,
                    mysql->received_end - mysql->received_start);
            mysql->received_end -= mysql->received_start;
            mysql->received_start = 0;
        }
        if (mysql->received_capacity - mysql->received_end < 8192 ||
            mysql->received_capacity < wanted) {
            size_t capacity = mysql->received_capacity * 2 + 16384;
            while (capacity < wanted) {
                capacity *= 2;
            }
            mysql->received = realloc(mysql->received, capacity);
            if (mysql->received == NULL) {
                out_of_memory();
            }
            mysql->received_capacity = capacity;
        }
        unsigned char *into = mysql->received + mysql->received_end;
        size_t room = mysql->received_capacity - mysql->received_end;
        long got;
        if (mysql->tls != NULL) {
            got = destrier_tls_receive(mysql->tls, into, room);
        } else {
            do {
                got = recv(mysql->socket, into, room, 0);
            } while (got < 0 && errno == EINTR);
        }
        if (got <= 0) {
            return false;
        }
        mysql->received_end += (size_t)got;
    }
    return true;
}

// Reads the next packet into `mysql->packet`; false when the connection
// ended.
static bool my_read(Mysql *mysql) {
    mysql->packet_length = 0;
    for (;;) {
        if (!my_fill(mysql, 4)) {
            return false;
        }
        const unsigned char *header = mysql->received + mysql->received_start;
        size_t size = (size_t)header[0] | (size_t)header[1] << 8 | (size_t)header[2] << 16;
        mysql->sequence = (uint8_t)(header[3] + 1);
        if (!my_fill(mysql, 4 + size)) {
            return false;
        }
        if (mysql->packet_length + size + 1 > mysql->packet_capacity) {
            size_t capacity = mysql->packet_capacity * 2 + size + 1024;
            mysql->packet = realloc(mysql->packet, capacity);
            if (mysql->packet == NULL) {
                out_of_memory();
            }
            mysql->packet_capacity = capacity;
        }
        memcpy(mysql->packet + mysql->packet_length,
               mysql->received + mysql->received_start + 4, size);
        mysql->packet_length += size;
        mysql->received_start += 4 + size;
        // A packet of the largest size is continued in the next one.
        if (size < 0xffffff) {
            mysql->packet[mysql->packet_length] = 0;
            return true;
        }
    }
}

// Starts a packet: room for its header, filled in by `my_send`.
static void my_start(Mysql *mysql) {
    mysql->out.length = 0;
    text_add(&mysql->out, "\0\0\0\0", 4);
}

static void my_byte(Mysql *mysql, unsigned char byte) {
    text_add(&mysql->out, (const char *)&byte, 1);
}

static void my_16(Mysql *mysql, uint16_t value) {
    unsigned char bytes[2] = {(unsigned char)value, (unsigned char)(value >> 8)};
    text_add(&mysql->out, (const char *)bytes, 2);
}

static void my_32(Mysql *mysql, uint32_t value) {
    unsigned char bytes[4] = {(unsigned char)value, (unsigned char)(value >> 8),
                              (unsigned char)(value >> 16), (unsigned char)(value >> 24)};
    text_add(&mysql->out, (const char *)bytes, 4);
}

static void my_64(Mysql *mysql, uint64_t value) {
    my_32(mysql, (uint32_t)value);
    my_32(mysql, (uint32_t)(value >> 32));
}

// A length-encoded integer.
static void my_lenenc(Mysql *mysql, uint64_t value) {
    if (value < 251) {
        my_byte(mysql, (unsigned char)value);
    } else if (value < 0x10000) {
        my_byte(mysql, 0xfc);
        my_16(mysql, (uint16_t)value);
    } else if (value < 0x1000000) {
        my_byte(mysql, 0xfd);
        my_16(mysql, (uint16_t)value);
        my_byte(mysql, (unsigned char)(value >> 16));
    } else {
        my_byte(mysql, 0xfe);
        my_64(mysql, value);
    }
}

static void my_lenenc_bytes(Mysql *mysql, const char *bytes, size_t length) {
    my_lenenc(mysql, length);
    text_add(&mysql->out, bytes, length);
}

// Sends the packet written since `my_start`, split in pieces of at most
// 16 MiB - 1 as the protocol has it.
static bool my_send(Mysql *mysql) {
    unsigned char *bytes = (unsigned char *)mysql->out.bytes;
    size_t length = mysql->out.length - 4;
    if (length < 0xffffff) {
        bytes[0] = (unsigned char)length;
        bytes[1] = (unsigned char)(length >> 8);
        bytes[2] = (unsigned char)(length >> 16);
        bytes[3] = mysql->sequence++;
        return my_send_bytes(mysql, bytes, length + 4);
    }
    size_t at = 4;
    for (;;) {
        size_t piece = length > 0xffffff ? 0xffffff : length;
        unsigned char header[4] = {(unsigned char)piece, (unsigned char)(piece >> 8),
                                   (unsigned char)(piece >> 16), mysql->sequence++};
        if (!my_send_bytes(mysql, header, 4) || !my_send_bytes(mysql, bytes + at, piece)) {
            return false;
        }
        at += piece;
        length -= piece;
        if (piece < 0xffffff) {
            return true;
        }
    }
}

// Reading a packet's payload.
typedef struct MyReader {
    const unsigned char *at;
    const unsigned char *end;
} MyReader;

static MyReader my_reader(Mysql *mysql) {
    return (MyReader){mysql->packet, mysql->packet + mysql->packet_length};
}

static uint64_t my_read_fixed(MyReader *reader, int bytes) {
    uint64_t value = 0;
    for (int index = 0; index < bytes && reader->at < reader->end; index++) {
        value |= (uint64_t)*reader->at++ << (8 * index);
    }
    return value;
}

// A length-encoded integer; `*null` when it is the NULL marker (0xfb).
static uint64_t my_read_lenenc(MyReader *reader, bool *null) {
    if (null != NULL) {
        *null = false;
    }
    if (reader->at >= reader->end) {
        return 0;
    }
    unsigned char first = *reader->at++;
    switch (first) {
    case 0xfb:
        if (null != NULL) {
            *null = true;
        }
        return 0;
    case 0xfc:
        return my_read_fixed(reader, 2);
    case 0xfd:
        return my_read_fixed(reader, 3);
    case 0xfe:
        return my_read_fixed(reader, 8);
    default:
        return first;
    }
}

// A length-encoded string, pointing into the packet.
static const char *my_read_string(MyReader *reader, size_t *length, bool *null) {
    uint64_t size = my_read_lenenc(reader, null);
    if (size > (uint64_t)(reader->end - reader->at)) {
        size = (uint64_t)(reader->end - reader->at);
    }
    const char *start = (const char *)reader->at;
    reader->at += size;
    *length = (size_t)size;
    return start;
}

static bool my_is_eof(Mysql *mysql) {
    return mysql->packet_length > 0 && mysql->packet_length < 9 && mysql->packet[0] == 0xfe;
}

static bool my_is_error(Mysql *mysql) {
    return mysql->packet_length > 0 && mysql->packet[0] == 0xff;
}

// An ERR packet's message, and its SQLSTATE in `code` (6 bytes).
static char *my_error(Mysql *mysql, char *code) {
    MyReader reader = my_reader(mysql);
    reader.at++;
    unsigned number = (unsigned)my_read_fixed(&reader, 2);
    char state[6] = "HY000";
    if (reader.at < reader.end && *reader.at == '#' && reader.end - reader.at >= 6) {
        memcpy(state, reader.at + 1, 5);
        reader.at += 6;
    }
    if (code != NULL) {
        memcpy(code, state, 6);
    }
    // A transaction that met another (deadlock, or a lock waited for too
    // long): its atomic block runs again (runtime.c).
    if (current_group != NULL &&
        (strcmp(state, "40001") == 0 || number == 1213 || number == 1205)) {
        atomic_conflict = true;
    }
    return text_format("%.*s (error %u)", (int)(reader.end - reader.at), (const char *)reader.at,
                       number);
}

// ----- Signing in --------------------------------------------------------------------------

// mysql_native_password: SHA1(password) XOR SHA1(scramble + SHA1(SHA1(password))).
static size_t my_native_answer(const char *password, const unsigned char *scramble,
                               unsigned char *out) {
    if (password[0] == '\0') {
        return 0;
    }
    unsigned char first[20];
    unsigned char second[20];
    destrier_sha1((const unsigned char *)password, strlen(password), first);
    destrier_sha1(first, 20, second);
    unsigned char joined[40];
    memcpy(joined, scramble, 20);
    memcpy(joined + 20, second, 20);
    unsigned char mixed[20];
    destrier_sha1(joined, 40, mixed);
    for (int index = 0; index < 20; index++) {
        out[index] = first[index] ^ mixed[index];
    }
    return 20;
}

// caching_sha2_password: SHA256(password) XOR SHA256(SHA256(SHA256(password)) + scramble).
static size_t my_sha2_answer(const char *password, const unsigned char *scramble,
                             unsigned char *out) {
    if (password[0] == '\0') {
        return 0;
    }
    unsigned char first[32];
    unsigned char second[32];
    destrier_sha256((const unsigned char *)password, strlen(password), first);
    destrier_sha256(first, 32, second);
    unsigned char joined[52];
    memcpy(joined, second, 32);
    memcpy(joined + 32, scramble, 20);
    unsigned char mixed[32];
    destrier_sha256(joined, 52, mixed);
    for (int index = 0; index < 32; index++) {
        out[index] = first[index] ^ mixed[index];
    }
    return 32;
}

static size_t my_auth_answer(const char *plugin, const char *password,
                             const unsigned char *scramble, unsigned char *out, char **failure) {
    if (strcmp(plugin, "mysql_native_password") == 0) {
        return my_native_answer(password, scramble, out);
    }
    if (strcmp(plugin, "caching_sha2_password") == 0) {
        return my_sha2_answer(password, scramble, out);
    }
    if (strcmp(plugin, "mysql_clear_password") == 0) {
        size_t length = strlen(password);
        memcpy(out, password, length + 1);
        return length + 1;
    }
    *failure = text_format("the server asks for the sign-in method %s, which Destrier does not "
                           "speak: use mysql_native_password or caching_sha2_password",
                           plugin);
    return 0;
}

// caching_sha2_password's full exchange: the password itself, in clear
// over TLS or a local socket, else encrypted with the server's RSA key.
static char *my_sha2_full(Mysql *mysql, const char *password, const unsigned char *scramble,
                          bool secure) {
    size_t length = strlen(password) + 1;
    if (secure) {
        my_start(mysql);
        text_add(&mysql->out, password, length);
        return my_send(mysql) ? NULL : copy_text("the connection to the database broke");
    }
    my_start(mysql);
    my_byte(mysql, 2);  // the server's public key, please
    if (!my_send(mysql) || !my_read(mysql)) {
        return copy_text("the connection to the database broke while signing in");
    }
    if (my_is_error(mysql)) {
        return my_error(mysql, NULL);
    }
    if (mysql->packet_length < 2 || mysql->packet[0] != 1) {
        return copy_text("the server did not give its public key for signing in");
    }
    char *pem = allocate_bytes(mysql->packet_length);
    memcpy(pem, mysql->packet + 1, mysql->packet_length - 1);
    pem[mysql->packet_length - 1] = '\0';
    unsigned char *mixed = allocate_bytes(length);
    for (size_t index = 0; index < length; index++) {
        mixed[index] = (unsigned char)password[index] ^ scramble[index % 20];
    }
    unsigned char encrypted[1024];
    long size = destrier_rsa_oaep_encrypt(pem, mixed, length, encrypted, sizeof encrypted);
    free(mixed);
    free(pem);
    if (size < 0) {
        return copy_text("cannot encrypt the password with the server's public key");
    }
    my_start(mysql);
    text_add(&mysql->out, (const char *)encrypted, (size_t)size);
    return my_send(mysql) ? NULL : copy_text("the connection to the database broke");
}

static char *my_sign_in(Mysql *mysql, MyAddress *address, uint32_t capabilities,
                        const char *plugin_offered, unsigned char *scramble, bool secure) {
    char plugin[64];
    snprintf(plugin, sizeof plugin, "%s",
             plugin_offered[0] != '\0' ? plugin_offered : "mysql_native_password");
    // An unknown method offered first: answer as native and let the server
    // switch to the one the user has.
    if (strcmp(plugin, "mysql_native_password") != 0 &&
        strcmp(plugin, "caching_sha2_password") != 0) {
        snprintf(plugin, sizeof plugin, "mysql_native_password");
    }
    char *failure = NULL;
    unsigned char answer[64];
    size_t answer_length = my_auth_answer(plugin, address->password, scramble, answer, &failure);
    if (failure != NULL) {
        return failure;
    }
    my_start(mysql);
    my_32(mysql, capabilities);
    my_32(mysql, 1u << 24);  // the largest packet
    my_byte(mysql, 45);      // utf8mb4
    for (int index = 0; index < 23; index++) {
        my_byte(mysql, 0);
    }
    text_add(&mysql->out, address->user, strlen(address->user) + 1);
    my_lenenc_bytes(mysql, (const char *)answer, answer_length);
    if (capabilities & MY_CONNECT_WITH_DB) {
        text_add(&mysql->out, address->name, strlen(address->name) + 1);
    }
    text_add(&mysql->out, plugin, strlen(plugin) + 1);
    if (!my_send(mysql)) {
        return copy_text("the connection to the database broke while signing in");
    }
    for (;;) {
        if (!my_read(mysql)) {
            return copy_text("the connection to the database broke while signing in");
        }
        unsigned char first = mysql->packet_length > 0 ? mysql->packet[0] : 0xff;
        if (first == 0x00) {
            return NULL;  // OK: signed in
        }
        if (first == 0xff) {
            return my_error(mysql, NULL);
        }
        if (first == 0xfe) {
            // AuthSwitchRequest: another method, with a new scramble.
            MyReader reader = my_reader(mysql);
            reader.at++;
            size_t name_length = strnlen((const char *)reader.at, (size_t)(reader.end - reader.at));
            snprintf(plugin, sizeof plugin, "%.*s", (int)name_length, (const char *)reader.at);
            reader.at += name_length + 1;
            size_t data = reader.at < reader.end ? (size_t)(reader.end - reader.at) : 0;
            if (data > 0 && reader.at[data - 1] == 0) {
                data--;
            }
            memset(scramble, 0, 20);
            memcpy(scramble, reader.at, data < 20 ? data : 20);
            answer_length = my_auth_answer(plugin, address->password, scramble, answer, &failure);
            if (failure != NULL) {
                return failure;
            }
            my_start(mysql);
            text_add(&mysql->out, (const char *)answer, answer_length);
            if (!my_send(mysql)) {
                return copy_text("the connection to the database broke while signing in");
            }
            continue;
        }
        if (first == 0x01 && mysql->packet_length >= 2 &&
            strcmp(plugin, "caching_sha2_password") == 0) {
            if (mysql->packet[1] == 3) {
                continue;  // fast sign-in done: the OK follows
            }
            if (mysql->packet[1] == 4) {
                failure = my_sha2_full(mysql, address->password, scramble, secure);
                if (failure != NULL) {
                    return failure;
                }
                continue;
            }
        }
        return copy_text("unexpected answer from the database while signing in");
    }
}

// ----- Connecting ------------------------------------------------------------------------

static int my_socket_connect(MyAddress *address, char **failure) {
    if (address->socket_path != NULL) {
        struct sockaddr_un place;
        memset(&place, 0, sizeof place);
        place.sun_family = AF_UNIX;
        snprintf(place.sun_path, sizeof place.sun_path, "%s", address->socket_path);
        int fd = socket(AF_UNIX, SOCK_STREAM, 0);
        if (fd < 0 || connect(fd, (struct sockaddr *)&place, sizeof place) != 0) {
            *failure = text_format("cannot connect to the database at %s: %s", place.sun_path,
                                   strerror(errno));
            if (fd >= 0) {
                socket_close(fd);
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
        *failure = text_format("cannot find the database host %s: %s", address->host,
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
        socket_close(fd);
        fd = -1;
    }
    freeaddrinfo(found);
    if (fd < 0) {
        *failure = text_format("cannot connect to the database at %s:%s: %s", address->host,
                               address->port, strerror(last_error));
        return -1;
    }
    int on = 1;
    setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &on, sizeof on);
    return fd;
}

static void my_prepared_free(Mysql *mysql) {
    MyPrepared *prepared = mysql->prepared;
    while (prepared != NULL) {
        MyPrepared *next = prepared->next;
        free(prepared->text);
        free(prepared->places);
        free(prepared);
        prepared = next;
    }
    mysql->prepared = NULL;
    mysql->prepared_count = 0;
}

static void my_close(Mysql *mysql) {
    if (mysql->socket >= 0) {
        mysql->sequence = 0;
        my_start(mysql);
        my_byte(mysql, 0x01);  // COM_QUIT
        my_send(mysql);
    }
    destrier_tls_end(mysql->tls);
    if (mysql->socket >= 0) {
        socket_close(mysql->socket);
    }
    my_prepared_free(mysql);
    free(mysql->received);
    free(mysql->packet);
    free(mysql->out.bytes);
    free(mysql->version);
    free(mysql);
}

static char *my_command_text(Mysql *mysql, const char *statement, Cells *cells,
                             int64_t *columns, int64_t *changed, char *code, bool *broken);

static char *mysql_connect(Database *database, Connection *connection) {
    MyAddress address;
    char *failure = my_address_parse(database->address, &address);
    if (failure != NULL) {
        my_address_free(&address);
        return failure;
    }
    // ssl-mode as MySQL's own client reads it (Postgres' sslmode words too).
    const char *mode = address.ssl_mode;
    bool ask = true;
    bool must = false;
    int verify = 0;
    if (strcasecmp(mode, "disabled") == 0 || strcasecmp(mode, "disable") == 0) {
        ask = false;
    } else if (strcasecmp(mode, "preferred") == 0 || strcasecmp(mode, "prefer") == 0) {
        must = false;
    } else if (strcasecmp(mode, "required") == 0 || strcasecmp(mode, "require") == 0) {
        must = true;
        verify = address.ssl_ca != NULL ? 1 : 0;
    } else if (strcasecmp(mode, "verify_ca") == 0 || strcasecmp(mode, "verify-ca") == 0) {
        must = true;
        verify = 1;
    } else if (strcasecmp(mode, "verify_identity") == 0 ||
               strcasecmp(mode, "verify-full") == 0) {
        must = true;
        verify = 2;
    } else {
        failure = text_format("unknown ssl-mode %s: use DISABLED, PREFERRED, REQUIRED, VERIFY_CA "
                              "or VERIFY_IDENTITY",
                              mode);
        my_address_free(&address);
        return failure;
    }
    bool local = address.socket_path != NULL;
    if (local) {
        ask = false;
        must = false;
    }
    int fd = my_socket_connect(&address, &failure);
    if (fd < 0) {
        my_address_free(&address);
        return failure;
    }
    Mysql *mysql = allocate_bytes(sizeof(Mysql));
    memset(mysql, 0, sizeof(Mysql));
    mysql->socket = fd;
    bool wants_mariadb = database->driver == DRIVER_MARIADB;
    // The server's greeting (HandshakeV10).
    unsigned char scramble[21] = {0};
    char plugin[64] = "";
    uint32_t server_capabilities = 0;
    if (!my_read(mysql)) {
        failure = copy_text("the database closed the connection before greeting");
    } else if (my_is_error(mysql)) {
        failure = my_error(mysql, NULL);
    } else if (mysql->packet[0] != 10) {
        failure = copy_text("the server does not speak the MySQL protocol version 10");
    } else {
        MyReader reader = my_reader(mysql);
        reader.at++;
        size_t version_length = strnlen((const char *)reader.at, (size_t)(reader.end - reader.at));
        mysql->version = allocate_bytes(version_length + 1);
        memcpy(mysql->version, reader.at, version_length);
        mysql->version[version_length] = '\0';
        reader.at += version_length + 1;
        my_read_fixed(&reader, 4);  // connection id
        if (reader.end - reader.at >= 8) {
            memcpy(scramble, reader.at, 8);
        }
        reader.at += 9;
        server_capabilities = (uint32_t)my_read_fixed(&reader, 2);
        my_read_fixed(&reader, 1);  // character set
        my_read_fixed(&reader, 2);  // status
        server_capabilities |= (uint32_t)my_read_fixed(&reader, 2) << 16;
        size_t data_length = (size_t)my_read_fixed(&reader, 1);
        reader.at += 10;
        size_t rest = data_length > 8 ? data_length - 8 : 13;
        if (rest > 13) {
            rest = 13;
        }
        if (reader.end - reader.at >= (long)rest) {
            memcpy(scramble + 8, reader.at, rest > 12 ? 12 : rest);
            reader.at += rest;
        }
        if (reader.at < reader.end) {
            snprintf(plugin, sizeof plugin, "%.*s",
                     (int)strnlen((const char *)reader.at, (size_t)(reader.end - reader.at)),
                     (const char *)reader.at);
        }
        mysql->mariadb = strstr(mysql->version, "MariaDB") != NULL;
        if (mysql->mariadb != wants_mariadb) {
            failure = text_format(
                "%s is a %s server (version %s): use a %s URL, or %s(...), for it",
                database->address, mysql->mariadb ? "MariaDB" : "MySQL", mysql->version,
                mysql->mariadb ? "mariadb://" : "mysql://", mysql->mariadb ? "mariadb" : "mysql");
        }
    }
    uint32_t capabilities = MY_LONG_PASSWORD | MY_FOUND_ROWS | MY_LONG_FLAG | MY_PROTOCOL_41 |
                            MY_TRANSACTIONS | MY_SECURE_CONNECTION | MY_MULTI_STATEMENTS |
                            MY_MULTI_RESULTS | MY_PS_MULTI_RESULTS | MY_PLUGIN_AUTH |
                            MY_PLUGIN_AUTH_LENENC;
    if (address.name != NULL) {
        capabilities |= MY_CONNECT_WITH_DB;
    }
    capabilities &= server_capabilities | MY_CONNECT_WITH_DB;
    if (failure == NULL && ask) {
        if (server_capabilities & MY_SSL) {
            capabilities |= MY_SSL;
            my_start(mysql);
            my_32(mysql, capabilities);
            my_32(mysql, 1u << 24);
            my_byte(mysql, 45);
            for (int index = 0; index < 23; index++) {
                my_byte(mysql, 0);
            }
            if (!my_send(mysql)) {
                failure = copy_text("the connection to the database broke");
            } else {
                mysql->tls = destrier_tls_start(fd, address.host, verify, address.ssl_ca, &failure);
                if (mysql->tls == NULL && failure == NULL) {
                    failure = copy_text("cannot start TLS");
                }
            }
        } else if (must) {
            failure = text_format("the database server at %s does not offer TLS, which "
                                  "ssl-mode=%s requires",
                                  address.host, mode);
        }
    }
    if (failure == NULL) {
        failure = my_sign_in(mysql, &address, capabilities, plugin, scramble,
                             mysql->tls != NULL || local);
    }
    if (failure == NULL && mysql->mariadb) {
        // MariaDB (10.11.14 at least) crashes running again a prepared
        // statement that counts the rows of a query with an `IN` subquery
        // over joins: not when its derived tables are read on their own.
        // The compiler's derived tables (counting, rows to change) are
        // better read on their own anyway.
        char code[6];
        Cells cells = {0};
        int64_t columns = 0;
        int64_t changed = 0;
        bool broken = false;
        failure = my_command_text(mysql, "SET SESSION optimizer_switch = 'derived_merge=off'",
                                  &cells, &columns, &changed, code, &broken);
        cells_free(&cells);
    }
    if (failure == NULL) {
        char code[6];
        Cells cells = {0};
        int64_t columns = 0;
        int64_t changed = 0;
        bool broken = false;
        failure = my_command_text(mysql, MYSQL_SESSION, &cells, &columns, &changed, code, &broken);
        cells_free(&cells);
    }
    my_address_free(&address);
    if (failure != NULL) {
        my_close(mysql);
        return failure;
    }
    connection->handle = mysql;
    return NULL;
}

static void mysql_disconnect(Connection *connection) {
    my_close(connection->handle);
}

// ----- Results ----------------------------------------------------------------------------

// Column types of the protocol.
enum {
    MY_DECIMAL = 0,
    MY_TINY = 1,
    MY_SHORT = 2,
    MY_LONG = 3,
    MY_FLOAT = 4,
    MY_DOUBLE = 5,
    MY_NULL = 6,
    MY_TIMESTAMP = 7,
    MY_LONGLONG = 8,
    MY_INT24 = 9,
    MY_DATE = 10,
    MY_TIME = 11,
    MY_DATETIME = 12,
    MY_YEAR = 13,
    MY_NEWDATE = 14,
    MY_VARCHAR = 15,
    MY_BIT = 16,
    MY_NEWDECIMAL = 246,
    MY_BLOB = 252,
    MY_VAR_STRING = 253,
    MY_STRING = 254,
};

typedef struct MyColumn {
    unsigned char type;
    uint16_t flags;
    uint32_t length;
} MyColumn;

// A column definition packet (ColumnDefinition41).
static MyColumn my_column(Mysql *mysql) {
    MyReader reader = my_reader(mysql);
    size_t ignored;
    for (int index = 0; index < 6; index++) {  // catalog, schema, tables, names
        my_read_string(&reader, &ignored, NULL);
    }
    my_read_lenenc(&reader, NULL);  // 0x0c
    MyColumn column = {0};
    my_read_fixed(&reader, 2);  // character set
    column.length = (uint32_t)my_read_fixed(&reader, 4);
    column.type = (unsigned char)my_read_fixed(&reader, 1);
    column.flags = (uint16_t)my_read_fixed(&reader, 2);
    return column;
}

// The tag of a cell of this column: a BOOLEAN (TINYINT(1)) is a Bool.
static char my_tag(MyColumn *column) {
    switch (column->type) {
    case MY_TINY:
        return column->length == 1 ? 'b' : 'i';
    case MY_SHORT:
    case MY_LONG:
    case MY_LONGLONG:
    case MY_INT24:
    case MY_YEAR:
        return 'i';
    case MY_FLOAT:
    case MY_DOUBLE:
    case MY_DECIMAL:
    case MY_NEWDECIMAL:
        return 'r';
    default:
        return 't';
    }
}

// Reads column definitions (and the EOF after them, if any).
static bool my_read_columns(Mysql *mysql, uint64_t count, MyColumn *columns) {
    for (uint64_t index = 0; index < count; index++) {
        if (!my_read(mysql)) {
            return false;
        }
        columns[index] = my_column(mysql);
    }
    if (count > 0) {
        if (!my_read(mysql)) {
            return false;
        }
        // An EOF unless the server deprecated it (it then is not sent).
    }
    return true;
}

// An OK packet: rows changed and the status flags.
static uint16_t my_ok(Mysql *mysql, int64_t *changed) {
    MyReader reader = my_reader(mysql);
    reader.at++;
    uint64_t affected = my_read_lenenc(&reader, NULL);
    my_read_lenenc(&reader, NULL);  // last insert id
    uint16_t status = (uint16_t)my_read_fixed(&reader, 2);
    if (changed != NULL) {
        *changed = (int64_t)affected;
    }
    return status;
}

static uint16_t my_eof_status(Mysql *mysql) {
    if (mysql->packet_length >= 5) {
        return (uint16_t)(mysql->packet[3] | mysql->packet[4] << 8);
    }
    return 0;
}

// A text-protocol cell (all values as text) of a column.
static String *my_text_cell(MyColumn *column, const char *bytes, size_t length) {
    char tag = my_tag(column);
    if (tag == 'b') {
        return tagged_c('b', length > 0 && bytes[0] != '0' ? "1" : "0");
    }
    return tagged(tag, bytes, length);
}

// Formats a binary DATE/DATETIME value.
static String *my_binary_time(MyReader *reader, unsigned char type) {
    size_t length = (size_t)my_read_fixed(reader, 1);
    unsigned year = 0, month = 0, day = 0, hour = 0, minute = 0, second = 0;
    unsigned long micro = 0;
    if (length >= 4) {
        year = (unsigned)my_read_fixed(reader, 2);
        month = (unsigned)my_read_fixed(reader, 1);
        day = (unsigned)my_read_fixed(reader, 1);
    }
    if (length >= 7) {
        hour = (unsigned)my_read_fixed(reader, 1);
        minute = (unsigned)my_read_fixed(reader, 1);
        second = (unsigned)my_read_fixed(reader, 1);
    }
    if (length >= 11) {
        micro = (unsigned long)my_read_fixed(reader, 4);
    }
    char text[40];
    if (type == MY_DATE || type == MY_NEWDATE) {
        snprintf(text, sizeof text, "%04u-%02u-%02u", year, month, day);
    } else {
        snprintf(text, sizeof text, "%04u-%02u-%02u %02u:%02u:%02u.%06lu", year, month, day, hour,
                 minute, second, micro);
    }
    return tagged_c('t', text);
}

static String *my_binary_cell(MyColumn *column, MyReader *reader) {
    bool is_unsigned = (column->flags & 0x20) != 0;
    char number[48];
    switch (column->type) {
    case MY_TINY: {
        uint64_t raw = my_read_fixed(reader, 1);
        long long value = is_unsigned ? (long long)raw : (long long)(int8_t)raw;
        if (column->length == 1) {
            return tagged_c('b', value != 0 ? "1" : "0");
        }
        integer_text(value, number);
        return tagged_c('i', number);
    }
    case MY_SHORT:
    case MY_YEAR: {
        uint64_t raw = my_read_fixed(reader, 2);
        integer_text(is_unsigned ? (long long)raw : (long long)(int16_t)raw, number);
        return tagged_c('i', number);
    }
    case MY_LONG:
    case MY_INT24: {
        uint64_t raw = my_read_fixed(reader, 4);
        integer_text(is_unsigned ? (long long)raw : (long long)(int32_t)raw, number);
        return tagged_c('i', number);
    }
    case MY_LONGLONG: {
        uint64_t raw = my_read_fixed(reader, 8);
        if (is_unsigned && raw > INT64_MAX) {
            snprintf(number, sizeof number, "%llu", (unsigned long long)raw);
        } else {
            integer_text((long long)raw, number);
        }
        return tagged_c('i', number);
    }
    case MY_FLOAT: {
        uint32_t raw = (uint32_t)my_read_fixed(reader, 4);
        float value;
        memcpy(&value, &raw, 4);
        snprintf(number, sizeof number, "%.9g", (double)value);
        return tagged_c('r', number);
    }
    case MY_DOUBLE: {
        uint64_t raw = my_read_fixed(reader, 8);
        double value;
        memcpy(&value, &raw, 8);
        snprintf(number, sizeof number, "%.17g", value);
        return tagged_c('r', number);
    }
    case MY_DATE:
    case MY_NEWDATE:
    case MY_DATETIME:
    case MY_TIMESTAMP:
        return my_binary_time(reader, column->type);
    case MY_TIME: {
        size_t length = (size_t)my_read_fixed(reader, 1);
        unsigned char bytes[12] = {0};
        for (size_t index = 0; index < length && index < 12; index++) {
            bytes[index] = (unsigned char)my_read_fixed(reader, 1);
        }
        unsigned long days = (unsigned long)bytes[1] | (unsigned long)bytes[2] << 8 |
                             (unsigned long)bytes[3] << 16 | (unsigned long)bytes[4] << 24;
        snprintf(number, sizeof number, "%s%02lu:%02u:%02u", bytes[0] ? "-" : "",
                 days * 24 + bytes[5], bytes[6], bytes[7]);
        return tagged_c('t', number);
    }
    default: {
        size_t length;
        const char *bytes = my_read_string(reader, &length, NULL);
        return tagged(my_tag(column), bytes, length);
    }
    }
}

// Reads one result after its column count: column definitions, then rows
// until EOF (or an ERR). Gives the status of its end, or -1 when the
// connection broke; `*failure` on an error.
static int my_result_rows(Mysql *mysql, uint64_t count, bool binary, Cells *cells,
                          int64_t *columns, char **failure, char *code) {
    MyColumn *definitions = allocate_bytes(sizeof(MyColumn) * (count > 0 ? count : 1));
    if (!my_read_columns(mysql, count, definitions)) {
        free(definitions);
        return -1;
    }
    if (columns != NULL) {
        *columns = (int64_t)count;
    }
    for (;;) {
        if (!my_read(mysql)) {
            free(definitions);
            return -1;
        }
        if (my_is_error(mysql)) {
            if (*failure == NULL) {
                *failure = my_error(mysql, code);
            }
            free(definitions);
            return 0;
        }
        if (my_is_eof(mysql)) {
            free(definitions);
            return my_eof_status(mysql);
        }
        MyReader reader = my_reader(mysql);
        if (binary) {
            reader.at++;  // 0x00
            const unsigned char *nulls = reader.at;
            reader.at += (count + 7 + 2) / 8;
            for (uint64_t column = 0; column < count; column++) {
                size_t bit = (size_t)column + 2;
                if (nulls[bit / 8] & (1u << (bit % 8))) {
                    cells_add(cells, tagged('n', "", 0));
                } else {
                    cells_add(cells, my_binary_cell(&definitions[column], &reader));
                }
            }
        } else {
            for (uint64_t column = 0; column < count; column++) {
                bool null = false;
                size_t length;
                const char *bytes = my_read_string(&reader, &length, &null);
                cells_add(cells, null ? tagged('n', "", 0)
                                      : my_text_cell(&definitions[column], bytes, length));
            }
        }
    }
}

// Reads the answers to a command or an execution: OK, ERR, or result sets,
// as long as the server says more follow. The rows of the last result
// with columns are kept.
static char *my_answers(Mysql *mysql, bool binary, Cells *cells, int64_t *columns,
                        int64_t *changed, char *code, bool *broken) {
    char *failure = NULL;
    for (;;) {
        if (!my_read(mysql)) {
            *broken = true;
            free(failure);
            return copy_text("the connection to the database broke");
        }
        uint16_t status;
        if (my_is_error(mysql)) {
            if (failure == NULL) {
                failure = my_error(mysql, code);
            }
            return failure;  // nothing follows an error
        }
        if (mysql->packet[0] == 0x00) {
            int64_t affected = 0;
            status = my_ok(mysql, &affected);
            if (changed != NULL) {
                *changed = affected;
            }
        } else {
            MyReader reader = my_reader(mysql);
            uint64_t count = my_read_lenenc(&reader, NULL);
            cells_free(cells);
            int result = my_result_rows(mysql, count, binary, cells, columns, &failure, code);
            if (result < 0) {
                *broken = true;
                free(failure);
                return copy_text("the connection to the database broke");
            }
            status = (uint16_t)result;
            if (failure != NULL) {
                return failure;
            }
        }
        if (!(status & MY_MORE_RESULTS)) {
            return failure;
        }
    }
}

// ----- Statements -----------------------------------------------------------------------

// A command with no parameters, perhaps several statements: COM_QUERY.
static char *my_command_text(Mysql *mysql, const char *statement, Cells *cells,
                             int64_t *columns, int64_t *changed, char *code, bool *broken) {
    mysql->sequence = 0;
    my_start(mysql);
    my_byte(mysql, 0x03);
    text_add_c(&mysql->out, statement);
    if (!my_send(mysql)) {
        *broken = true;
        return copy_text("the connection to the database broke");
    }
    return my_answers(mysql, false, cells, columns, changed, code, broken);
}

static void my_statement_close(Mysql *mysql, uint32_t id) {
    mysql->sequence = 0;
    my_start(mysql);
    my_byte(mysql, 0x19);  // COM_STMT_CLOSE: no answer
    my_32(mysql, id);
    my_send(mysql);
}

// The text sent to the server for the program's: each `$n` (the n-th
// value) and `?` (the values after the numbered ones, in turn) as `?`, and
// in `*places` the value each `?` takes, from 0. Quoted text, names and
// comments are left as they are.
static char *my_placeholders(const char *text, int64_t **places) {
    int64_t numbered = 0;
    size_t count = 0;
    for (int pass = 0; pass < 2; pass++) {
        Text out = {0};
        int64_t next = numbered;
        size_t found = 0;
        const char *cursor = text;
        while (*cursor != '\0') {
            char c = *cursor;
            if (c == '\'' || c == '"' || c == '`') {
                const char *end = cursor + 1;
                while (*end != '\0' && !(*end == c && end[1] != c)) {
                    end += *end == c ? 2 : 1;
                }
                if (*end == c) {
                    end++;
                }
                if (pass == 1) {
                    text_add(&out, cursor, (size_t)(end - cursor));
                }
                cursor = end;
                continue;
            }
            if ((c == '-' && cursor[1] == '-') || c == '#') {
                const char *end = cursor + strcspn(cursor, "\n");
                if (pass == 1) {
                    text_add(&out, cursor, (size_t)(end - cursor));
                }
                cursor = end;
                continue;
            }
            if (c == '/' && cursor[1] == '*') {
                const char *end = strstr(cursor + 2, "*/");
                end = end != NULL ? end + 2 : cursor + strlen(cursor);
                if (pass == 1) {
                    text_add(&out, cursor, (size_t)(end - cursor));
                }
                cursor = end;
                continue;
            }
            if (c == '$' && isdigit((unsigned char)cursor[1])) {
                char *end = NULL;
                int64_t number = strtoll(cursor + 1, &end, 10);
                if (pass == 0) {
                    if (number > numbered) {
                        numbered = number;
                    }
                    count++;
                } else {
                    (*places)[found++] = number - 1;
                    text_add_c(&out, "?");
                }
                cursor = end;
                continue;
            }
            if (c == '?') {
                if (pass == 0) {
                    count++;
                } else {
                    (*places)[found++] = next++;
                    text_add_c(&out, "?");
                }
                cursor++;
                continue;
            }
            if (pass == 1) {
                text_add(&out, cursor, 1);
            }
            cursor++;
        }
        if (pass == 1) {
            if (out.bytes == NULL) {
                text_add_c(&out, "");
            }
            return out.bytes;
        }
        *places = allocate_bytes(sizeof(int64_t) * (count + 1));
    }
    return NULL;
}

// The statement prepared on this connection, preparing it the first time.
static char *my_prepare(Mysql *mysql, const char *statement, MyPrepared **out, char *code,
                        bool *broken) {
    MyPrepared *before = NULL;
    for (MyPrepared *found = mysql->prepared; found != NULL; found = found->next) {
        if (strcmp(found->text, statement) == 0) {
            // Most recently used first.
            if (before != NULL) {
                before->next = found->next;
                found->next = mysql->prepared;
                mysql->prepared = found;
            }
            *out = found;
            return NULL;
        }
        before = found;
    }
    int64_t *places = NULL;
    char *server_text = my_placeholders(statement, &places);
    mysql->sequence = 0;
    my_start(mysql);
    my_byte(mysql, 0x16);  // COM_STMT_PREPARE
    text_add_c(&mysql->out, server_text);
    free(server_text);
    if (!my_send(mysql) || !my_read(mysql)) {
        free(places);
        *broken = true;
        return copy_text("the connection to the database broke");
    }
    if (my_is_error(mysql)) {
        free(places);
        return my_error(mysql, code);
    }
    MyReader reader = my_reader(mysql);
    reader.at++;
    MyPrepared *prepared = allocate_bytes(sizeof(MyPrepared));
    prepared->places = places;
    prepared->id = (uint32_t)my_read_fixed(&reader, 4);
    prepared->columns = (uint16_t)my_read_fixed(&reader, 2);
    prepared->parameters = (uint16_t)my_read_fixed(&reader, 2);
    prepared->text = copy_text(statement);
    MyColumn *ignored = allocate_bytes(sizeof(MyColumn) *
                                       (size_t)(prepared->parameters + prepared->columns + 1));
    bool read = my_read_columns(mysql, prepared->parameters, ignored) &&
                my_read_columns(mysql, prepared->columns, ignored);
    free(ignored);
    if (!read) {
        free(prepared->text);
        free(prepared->places);
        free(prepared);
        *broken = true;
        return copy_text("the connection to the database broke");
    }
    prepared->next = mysql->prepared;
    mysql->prepared = prepared;
    mysql->prepared_count++;
    // Too many kept: the least recently used is closed.
    if (mysql->prepared_count > MY_PREPARED_KEEP) {
        MyPrepared *last = mysql->prepared;
        while (last->next != NULL && last->next->next != NULL) {
            last = last->next;
        }
        MyPrepared *dropped = last->next;
        last->next = NULL;
        my_statement_close(mysql, dropped->id);
        free(dropped->text);
        free(dropped->places);
        free(dropped);
        mysql->prepared_count--;
    }
    *out = prepared;
    return NULL;
}

// Drops a statement kept for this text (after the schema it was prepared
// against changed).
static void my_forget(Mysql *mysql, const char *statement) {
    MyPrepared **link = &mysql->prepared;
    while (*link != NULL) {
        if (strcmp((*link)->text, statement) == 0) {
            MyPrepared *dropped = *link;
            *link = dropped->next;
            my_statement_close(mysql, dropped->id);
            free(dropped->text);
            free(dropped->places);
            free(dropped);
            mysql->prepared_count--;
            return;
        }
        link = &(*link)->next;
    }
}

static char *my_execute_prepared(Mysql *mysql, MyPrepared *prepared, List *parameters,
                                 Cells *cells, int64_t *columns, int64_t *changed, char *code,
                                 bool *broken) {
    int64_t given = parameters != NULL ? parameters->length : 0;
    int64_t count = prepared->parameters;
    for (int64_t index = 0; index < count; index++) {
        if (prepared->places[index] < 0 || prepared->places[index] >= given) {
            return text_format("the statement takes more values than the %lld given",
                               (long long)given);
        }
    }
    mysql->sequence = 0;
    my_start(mysql);
    my_byte(mysql, 0x17);  // COM_STMT_EXECUTE
    my_32(mysql, prepared->id);
    my_byte(mysql, 0);   // no cursor
    my_32(mysql, 1);     // iterations
    if (count > 0) {
        size_t bitmap = (size_t)(count + 7) / 8;
        size_t start = mysql->out.length;
        for (size_t index = 0; index < bitmap; index++) {
            my_byte(mysql, 0);
        }
        for (int64_t index = 0; index < count; index++) {
            String *value;
            memcpy(&value, parameters->data + (size_t)prepared->places[index] * sizeof(String *),
                   sizeof(String *));
            if (value->bytes[0] == 'n') {
                mysql->out.bytes[start + (size_t)index / 8] |= (char)(1 << (index % 8));
            }
        }
        my_byte(mysql, 1);  // types follow
        for (int64_t index = 0; index < count; index++) {
            String *value;
            memcpy(&value, parameters->data + (size_t)prepared->places[index] * sizeof(String *),
                   sizeof(String *));
            switch (value->bytes[0]) {
            case 'i':
            case 'b':
                my_byte(mysql, MY_LONGLONG);
                break;
            case 'r':
                my_byte(mysql, MY_DOUBLE);
                break;
            case 'n':
                my_byte(mysql, MY_NULL);
                break;
            case 'v':
                my_byte(mysql, MY_BLOB);  // binary: four bytes a number
                break;
            default:
                my_byte(mysql, MY_VAR_STRING);
                break;
            }
            my_byte(mysql, 0);
        }
        for (int64_t index = 0; index < count; index++) {
            String *value;
            memcpy(&value, parameters->data + (size_t)prepared->places[index] * sizeof(String *),
                   sizeof(String *));
            const char *text = value->bytes + 1;
            size_t length = (size_t)(value->length - 1);
            switch (value->bytes[0]) {
            case 'n':
                break;
            case 'i':
                my_64(mysql, (uint64_t)strtoll(text, NULL, 10));
                break;
            case 'b':
                my_64(mysql, text[0] == '1' ? 1 : 0);
                break;
            case 'r': {
                double number = strtod(text, NULL);
                uint64_t raw;
                memcpy(&raw, &number, 8);
                my_64(mysql, raw);
                break;
            }
            case 's': {
                // An instant: UTC text, `T` or space, perhaps an offset
                // (`Z`, `+00`): DATETIME text in UTC, as the session is.
                char instant[40];
                size_t keep = length < 26 ? length : 26;
                memcpy(instant, text, keep);
                instant[keep] = '\0';
                char *zone = strpbrk(instant + 10, "Z+");
                if (zone != NULL) {
                    *zone = '\0';
                }
                if (instant[10] == 'T') {
                    instant[10] = ' ';
                }
                my_lenenc_bytes(mysql, instant, strlen(instant));
                break;
            }
            case 'v': {
                // A vector, `[1,2.5,3]`: as the database keeps it, each
                // number a little-endian 32-bit float.
                double *numbers = NULL;
                int64_t size = vector_numbers(text, length, &numbers);
                if (size < 0) {
                    size = 0;
                }
                char *bytes = malloc((size_t)size * 4 + 1);
                for (int64_t at = 0; at < size; at++) {
                    float number = (float)numbers[at];
                    uint32_t raw;
                    memcpy(&raw, &number, 4);
                    for (int shift = 0; shift < 4; shift++) {
                        bytes[at * 4 + shift] = (char)((raw >> (8 * shift)) & 0xff);
                    }
                }
                my_lenenc_bytes(mysql, bytes, (size_t)size * 4);
                free(bytes);
                free(numbers);
                break;
            }
            default:
                my_lenenc_bytes(mysql, text, length);
                break;
            }
        }
    }
    if (!my_send(mysql)) {
        *broken = true;
        return copy_text("the connection to the database broke");
    }
    return my_answers(mysql, true, cells, columns, changed, code, broken);
}

// A statement with parameters: prepared once per connection, then run.
static char *my_run(Connection *connection, const char *statement, List *parameters,
                    Cells *cells, int64_t *columns, int64_t *changed) {
    Mysql *mysql = connection->handle;
    char code[6] = "";
    MyPrepared *prepared = NULL;
    char *failure = my_prepare(mysql, statement, &prepared, code, &connection->broken);
    if (failure != NULL) {
        return failure;
    }
    failure = my_execute_prepared(mysql, prepared, parameters, cells, columns, changed, code,
                                  &connection->broken);
    // A table changed under a kept statement (1615): prepared again.
    if (failure != NULL && !connection->broken && strstr(failure, "(error 1615)") != NULL) {
        free(failure);
        cells_free(cells);
        my_forget(mysql, statement);
        failure = my_prepare(mysql, statement, &prepared, code, &connection->broken);
        if (failure == NULL) {
            failure = my_execute_prepared(mysql, prepared, parameters, cells, columns, changed,
                                          code, &connection->broken);
        }
    }
    return failure;
}

static char *mysql_execute(Connection *connection, const char *statement, List *parameters,
                           Expected *expected, Cells *cells, int64_t *columns,
                           int64_t *changed) {
    (void)expected;  // the schema was checked when connecting
    Mysql *mysql = connection->handle;
    if (parameters == NULL) {
        char code[6] = "";
        return my_command_text(mysql, statement, cells, columns, changed, code,
                               &connection->broken);
    }
    // `RETURNING` the server lacks: the select after \x1d, run right after
    // on this connection, gives the rows.
    const char *then = strchr(statement, '\x1d');
    if (then == NULL) {
        return my_run(connection, statement, parameters, cells, columns, changed);
    }
    char *first = allocate_bytes((size_t)(then - statement) + 1);
    memcpy(first, statement, (size_t)(then - statement));
    first[then - statement] = '\0';
    int64_t ignored = 0;
    char *failure = my_run(connection, first, parameters, cells, &ignored, changed);
    free(first);
    cells_free(cells);
    if (failure == NULL) {
        int64_t found = 0;
        failure = my_run(connection, then + 1, parameters, cells, columns, &found);
    }
    return failure;
}

// ----- The schema -----------------------------------------------------------------------

// Creates the tables one statement at a time (each commits by itself),
// then runs `also` (statements ended by `;`).
static char *mysql_create(Connection *connection, const char *schema, const char *name,
                          const char *also) {
    char *creation = schema_section(schema, connection->driver);
    char *failure = run_each(connection, creation);
    free(creation);
    if (failure == NULL && also != NULL && also[0] != '\0') {
        failure = driver_command(connection, also);
    }
    if (failure != NULL) {
        char *message = text_format("cannot create the tables of %s: %s", name, failure);
        free(failure);
        failure = message;
    }
    return failure;
}

// Compares the database with the schema, as the lines of a description in
// any order (see `catalog` in src/sql/backend/mysql.rs).
static char *mysql_compare(Connection *connection, const char *schema, const char *name,
                           bool *empty) {
    char *check = schema_section(schema, SECTION_CHECK(connection->driver));
    char *expected = schema_section(schema, SECTION_EXPECTED(connection->driver));
    Cells cells = {0};
    int64_t columns = 0;
    *empty = false;
    char *failure = driver_query(connection, check, &cells, &columns);
    if (failure != NULL) {
        char *message = text_format("cannot read the schema of %s: %s", name, failure);
        free(failure);
        failure = message;
    } else {
        bool relation = false;
        for (size_t index = 0; index < cells.count; index++) {
            relation = relation || strncmp(cells.items[index]->bytes + 1, "relation ", 9) == 0;
        }
        if (!relation) {
            *empty = true;
        } else {
            char **expected_lines = NULL;
            size_t expected_count = split_in_place(expected, '\n', &expected_lines);
            char **found_lines = allocate_bytes(sizeof(char *) * (cells.count + 1));
            for (size_t index = 0; index < cells.count; index++) {
                found_lines[index] = cells.items[index]->bytes + 1;
            }
            const char *missing = NULL;
            const char *extra = NULL;
            for (size_t index = 0; index < expected_count && missing == NULL; index++) {
                if (expected_lines[index][0] != '\0' &&
                    !has_line(found_lines, cells.count, expected_lines[index])) {
                    missing = expected_lines[index];
                }
            }
            for (size_t index = 0; index < cells.count && extra == NULL; index++) {
                if (!has_line(expected_lines, expected_count, found_lines[index])) {
                    extra = found_lines[index];
                }
            }
            if (missing != NULL) {
                failure = text_format(
                    "the database does not match the schema declared for %s: it has no %s", name,
                    missing);
            } else if (extra != NULL) {
                failure = text_format("the database does not match the schema declared for "
                                      "%s: it has %s, which the schema does not declare",
                                      name, extra);
            }
            free(found_lines);
            free(expected_lines);
        }
    }
    cells_free(&cells);
    free(check);
    free(expected);
    return failure;
}
