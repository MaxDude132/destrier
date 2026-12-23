// The runtime's part for the `mail` module: an SMTP client, over the
// bundled Mbed TLS for TLS and STARTTLS, and the message's MIME encoding.
// Compiled into programs that send mail (driver.rs adds it).
//
// The module calls `destrier_mail_run` with an operation's name and its
// arguments as fields (each its length in characters, `:`, then the text),
// and gets fields back: "ok" and the server's last reply, or "error", the
// server's reply code (empty when none) and why.
//
// Inside an atomic group, a send stops before the line that ends the
// message's data: the connection waits in the group, and the server gets
// that line (and delivers) only when the outermost group commits. A group
// that fails, or runs again, closes the connection without it, so the
// server drops the message.

#include <ctype.h>
#include <fcntl.h>
#ifndef DESTRIER_WINDOWS
#include <netdb.h>
#endif
#ifndef DESTRIER_WINDOWS
#include <netinet/in.h>
#endif
#ifndef DESTRIER_WINDOWS
#include <poll.h>
#endif
#include <stdarg.h>
#ifndef DESTRIER_WINDOWS
#include <sys/time.h>
#endif

typedef struct DestrierTls DestrierTls;
DestrierTls *destrier_tls_start(int socket, const char *host, int verify, const char *root_file,
                            char **error);
int destrier_tls_send(DestrierTls *tls, const unsigned char *bytes, size_t length);
long destrier_tls_receive(DestrierTls *tls, unsigned char *bytes, size_t length);
void destrier_tls_end(DestrierTls *tls);
void destrier_base64(const unsigned char *input, size_t length, char *out, size_t room);
int destrier_random_bytes(unsigned char *out, size_t length);

// ----- Growing text ---------------------------------------------------------------------

typedef struct MailText {
    char *bytes;
    size_t length;
    size_t capacity;
} MailText;

static void mail_add(MailText *text, const char *bytes, size_t length) {
    if (text->length + length + 1 > text->capacity) {
        size_t capacity = text->capacity == 0 ? 256 : text->capacity;
        while (capacity < text->length + length + 1) {
            capacity *= 2;
        }
        text->bytes = realloc(text->bytes, capacity);
        if (text->bytes == NULL) {
            abort();
        }
        text->capacity = capacity;
    }
    memcpy(text->bytes + text->length, bytes, length);
    text->length += length;
    text->bytes[text->length] = '\0';
}

static void mail_add_c(MailText *text, const char *bytes) {
    mail_add(text, bytes, strlen(bytes));
}

static size_t mail_characters(const char *bytes, size_t length) {
    size_t count = 0;
    for (size_t index = 0; index < length; index++) {
        if (((unsigned char)bytes[index] & 0xC0) != 0x80) {
            count++;
        }
    }
    return count;
}

static void mail_field(MailText *text, const char *bytes, size_t length) {
    char size[32];
    int written = snprintf(size, sizeof size, "%zu:", mail_characters(bytes, length));
    mail_add(text, size, (size_t)written);
    mail_add(text, bytes, length);
}

static void mail_field_c(MailText *text, const char *bytes) {
    mail_field(text, bytes, strlen(bytes));
}

// The fields of `bytes`, each copied (NUL-terminated), at most `room`.
static size_t mail_fields(const char *bytes, size_t length, char **fields, size_t room) {
    size_t count = 0;
    const char *at = bytes;
    const char *end = bytes + length;
    while (at < end && count < room) {
        char *colon;
        unsigned long long characters = strtoull(at, &colon, 10);
        if (colon >= end || *colon != ':') {
            break;
        }
        const char *start = colon + 1;
        const char *stop = start;
        while (characters > 0 && stop < end) {
            stop++;
            while (stop < end && ((unsigned char)*stop & 0xC0) == 0x80) {
                stop++;
            }
            characters--;
        }
        fields[count] = strndup(start, (size_t)(stop - start));
        count++;
        at = stop;
    }
    return count;
}

// ----- The connection -------------------------------------------------------------------

typedef struct MailConnection {
    int socket;
    DestrierTls *tls;
    char buffer[4096];
    size_t start;
    size_t end;
    // What the server's EHLO answer offered.
    bool starttls;
    bool auth_plain;
    bool auth_login;
    bool smtputf8;
    bool eight_bit;
    // While held: the group whose commit sends the end of the data.
    Group *group;
    char *host;
    struct MailConnection *next;
} MailConnection;

static void mail_close(MailConnection *connection) {
    if (connection->tls != NULL) {
        destrier_tls_end(connection->tls);
    }
    if (connection->socket >= 0) {
        socket_close(connection->socket);
    }
    free(connection->host);
    free(connection);
}

static bool mail_send_bytes(MailConnection *connection, const char *bytes, size_t length) {
    if (connection->tls != NULL) {
        return destrier_tls_send(connection->tls, (const unsigned char *)bytes, length) == 0;
    }
    while (length > 0) {
        ssize_t sent = send(connection->socket, bytes, length, MSG_NOSIGNAL);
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

static bool mail_send_line(MailConnection *connection, const char *line) {
    return mail_send_bytes(connection, line, strlen(line)) &&
           mail_send_bytes(connection, "\r\n", 2);
}

static bool mail_fill(MailConnection *connection) {
    if (connection->start > 0) {
        memmove(connection->buffer, connection->buffer + connection->start,
                connection->end - connection->start);
        connection->end -= connection->start;
        connection->start = 0;
    }
    if (connection->end == sizeof connection->buffer) {
        return false;
    }
    long received;
    for (;;) {
        if (connection->tls != NULL) {
            received = destrier_tls_receive(connection->tls,
                                          (unsigned char *)connection->buffer + connection->end,
                                          sizeof connection->buffer - connection->end);
        } else {
            received = recv(connection->socket, connection->buffer + connection->end,
                            sizeof connection->buffer - connection->end, 0);
            if (received < 0 && errno == EINTR) {
                continue;
            }
        }
        break;
    }
    if (received <= 0) {
        return false;
    }
    connection->end += (size_t)received;
    return true;
}

// One line of the server's, without its line break; false when the
// connection closed, failed or timed out first.
static bool mail_read_line(MailConnection *connection, MailText *line) {
    line->length = 0;
    mail_add(line, "", 0);
    for (;;) {
        char *found = memchr(connection->buffer + connection->start, '\n',
                             connection->end - connection->start);
        if (found != NULL) {
            size_t length = (size_t)(found - (connection->buffer + connection->start));
            size_t kept = length;
            if (kept > 0 && connection->buffer[connection->start + kept - 1] == '\r') {
                kept--;
            }
            mail_add(line, connection->buffer + connection->start, kept);
            connection->start += length + 1;
            return true;
        }
        if (!mail_fill(connection)) {
            return false;
        }
    }
}

// A whole reply, its lines joined by line breaks without their codes; gives
// its code, or 0 when the connection failed. The caller frees `*text`.
static int mail_reply(MailConnection *connection, char **text) {
    MailText line = {0};
    MailText all = {0};
    mail_add(&all, "", 0);
    int code = 0;
    for (;;) {
        if (!mail_read_line(connection, &line) || line.length < 3) {
            code = 0;
            break;
        }
        code = atoi(line.bytes);
        if (all.length > 0) {
            mail_add(&all, "\n", 1);
        }
        if (line.length > 4) {
            mail_add(&all, line.bytes + 4, line.length - 4);
        }
        if (line.length == 3 || line.bytes[3] != '-') {
            break;
        }
    }
    free(line.bytes);
    *text = all.bytes;
    return code;
}

// ----- Failures ------------------------------------------------------------------------

typedef struct MailFailure {
    int code;
    char message[1024];
} MailFailure;

static bool mail_fail(MailFailure *failure, int code, const char *format, ...) {
    va_list arguments;
    va_start(arguments, format);
    failure->code = code;
    vsnprintf(failure->message, sizeof failure->message, format, arguments);
    va_end(arguments);
    return false;
}

// The server's reply, as the reason a step failed.
static bool mail_refused(MailFailure *failure, const char *doing, int code, const char *reply) {
    if (code == 0) {
        return mail_fail(failure, 0, "%s: the connection to the mail server was lost", doing);
    }
    char flat[700];
    snprintf(flat, sizeof flat, "%s", reply);
    for (char *at = flat; *at != '\0'; at++) {
        if (*at == '\n') {
            *at = ' ';
        }
    }
    return mail_fail(failure, code, "%s: the mail server answered %d %s", doing, code, flat);
}

// Sends a command and checks that the reply's code is `expected` (or, with
// `expected` below 10, that it starts with that digit).
static bool mail_command(MailConnection *connection, const char *command, int expected,
                         const char *doing, MailFailure *failure) {
    if (!mail_send_line(connection, command)) {
        return mail_fail(failure, 0, "%s: the connection to the mail server was lost", doing);
    }
    char *reply = NULL;
    int code = mail_reply(connection, &reply);
    bool good = expected < 10 ? code / 100 == expected : code == expected;
    if (!good) {
        mail_refused(failure, doing, code, reply);
    }
    free(reply);
    return good;
}

// ----- Connecting -----------------------------------------------------------------------

static bool mail_connect(MailConnection *connection, const char *host, const char *port,
                         int64_t milliseconds, MailFailure *failure) {
    struct addrinfo hints = {0};
    hints.ai_family = AF_UNSPEC;
    hints.ai_socktype = SOCK_STREAM;
    struct addrinfo *found = NULL;
    int looked = getaddrinfo(host, port, &hints, &found);
    if (looked != 0) {
        return mail_fail(failure, 0, "cannot find the mail server %s: %s", host,
                         gai_strerror(looked));
    }
    int last = ECONNREFUSED;
    for (struct addrinfo *at = found; at != NULL; at = at->ai_next) {
#ifdef SOCK_CLOEXEC
        int fd = socket(at->ai_family, at->ai_socktype | SOCK_CLOEXEC, at->ai_protocol);
        if (fd < 0) {
            last = errno;
            continue;
        }
#else
        // Apple's systems: no SOCK_CLOEXEC, and SIGPIPE turned off per socket.
        int fd = socket(at->ai_family, at->ai_socktype, at->ai_protocol);
        if (fd < 0) {
            last = errno;
            continue;
        }
        fcntl(fd, F_SETFD, FD_CLOEXEC);
#ifdef SO_NOSIGPIPE
        int quiet = 1;
        setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &quiet, sizeof quiet);
#endif
#endif
        socket_blocking(fd, 0);
        int result = connect(fd, at->ai_addr, at->ai_addrlen);
        if (result != 0 && errno == EINPROGRESS) {
            struct pollfd wait = {fd, POLLOUT, 0};
            int ready = poll(&wait, 1, (int)milliseconds);
            if (ready == 1) {
                int problem = 0;
                socklen_t size = sizeof problem;
                getsockopt(fd, SOL_SOCKET, SO_ERROR, &problem, &size);
                result = problem == 0 ? 0 : -1;
#ifdef DESTRIER_WINDOWS
                // Winsock's own number for the problem.
                WSASetLastError(problem);
                destrier_win_socket_errno();
#else
                errno = problem;
#endif
            } else {
                result = -1;
                errno = ready == 0 ? ETIMEDOUT : errno;
            }
        }
        if (result != 0) {
            last = errno;
            socket_close(fd);
            continue;
        }
        socket_blocking(fd, 1);
        struct timeval limit = {(time_t)(milliseconds / 1000),
                                (long)(milliseconds % 1000 * 1000)};
        setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &limit, sizeof limit);
        setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &limit, sizeof limit);
        connection->socket = fd;
        freeaddrinfo(found);
        return true;
    }
    freeaddrinfo(found);
    return mail_fail(failure, 0, "cannot connect to the mail server %s:%s: %s", host, port,
                     strerror(last));
}

static bool mail_tls(MailConnection *connection, const char *roots, MailFailure *failure) {
    char *problem = NULL;
    connection->tls = destrier_tls_start(connection->socket, connection->host, 2,
                                       roots[0] == '\0' ? NULL : roots, &problem);
    if (connection->tls == NULL) {
        mail_fail(failure, 0, "TLS with the mail server %s failed: %s", connection->host,
                  problem != NULL ? problem : "out of memory");
        free(problem);
        return false;
    }
    connection->start = connection->end = 0;
    return true;
}

static bool mail_hello(MailConnection *connection, MailFailure *failure) {
    char name[256] = "localhost";
    if (gethostname(name, sizeof name - 1) != 0 || name[0] == '\0') {
        strcpy(name, "localhost");
    }
    char command[300];
    snprintf(command, sizeof command, "EHLO %s", name);
    if (!mail_send_line(connection, command)) {
        return mail_fail(failure, 0, "greeting the mail server: the connection was lost");
    }
    char *reply = NULL;
    int code = mail_reply(connection, &reply);
    if (code != 250) {
        mail_refused(failure, "greeting the mail server", code, reply);
        free(reply);
        return false;
    }
    connection->starttls = connection->auth_plain = connection->auth_login = false;
    connection->smtputf8 = connection->eight_bit = false;
    for (char *line = reply; line != NULL && *line != '\0';) {
        char *next = strchr(line, '\n');
        if (next != NULL) {
            *next = '\0';
        }
        for (char *at = line; *at != '\0'; at++) {
            *at = (char)toupper((unsigned char)*at);
        }
        if (strcmp(line, "STARTTLS") == 0) {
            connection->starttls = true;
        } else if (strcmp(line, "SMTPUTF8") == 0) {
            connection->smtputf8 = true;
        } else if (strcmp(line, "8BITMIME") == 0) {
            connection->eight_bit = true;
        } else if (strncmp(line, "AUTH ", 5) == 0 || strncmp(line, "AUTH=", 5) == 0) {
            connection->auth_plain = connection->auth_plain || strstr(line, " PLAIN") != NULL;
            connection->auth_login = connection->auth_login || strstr(line, " LOGIN") != NULL;
        }
        line = next == NULL ? NULL : next + 1;
    }
    free(reply);
    return true;
}

static bool mail_is_loopback(int socket) {
    struct sockaddr_storage address;
    socklen_t size = sizeof address;
    if (getpeername(socket, (struct sockaddr *)&address, &size) != 0) {
        return false;
    }
    if (address.ss_family == AF_INET) {
        uint32_t ip = ntohl(((struct sockaddr_in *)&address)->sin_addr.s_addr);
        return (ip >> 24) == 127;
    }
    if (address.ss_family == AF_INET6) {
        struct in6_addr *ip = &((struct sockaddr_in6 *)&address)->sin6_addr;
        return IN6_IS_ADDR_LOOPBACK(ip) ||
               (IN6_IS_ADDR_V4MAPPED(ip) && ip->s6_addr[12] == 127);
    }
    return false;
}

static char *mail_base64_of(const char *bytes, size_t length) {
    size_t room = (length + 2) / 3 * 4 + 1;
    char *out = malloc(room);
    destrier_base64((const unsigned char *)bytes, length, out, room);
    return out;
}

static bool mail_sign_in(MailConnection *connection, const char *user, const char *password,
                         MailFailure *failure) {
    const char *doing = "signing in to the mail server";
    if (connection->auth_plain || !connection->auth_login) {
        // "\0user\0password", in base64.
        size_t user_length = strlen(user), password_length = strlen(password);
        size_t length = user_length + password_length + 2;
        char *plain = malloc(length);
        plain[0] = '\0';
        memcpy(plain + 1, user, user_length);
        plain[1 + user_length] = '\0';
        memcpy(plain + 2 + user_length, password, password_length);
        char *encoded = mail_base64_of(plain, length);
        free(plain);
        MailText command = {0};
        mail_add_c(&command, "AUTH PLAIN ");
        mail_add_c(&command, encoded);
        free(encoded);
        bool good = mail_command(connection, command.bytes, 235, doing, failure);
        free(command.bytes);
        return good;
    }
    if (!mail_command(connection, "AUTH LOGIN", 334, doing, failure)) {
        return false;
    }
    char *encoded = mail_base64_of(user, strlen(user));
    bool good = mail_command(connection, encoded, 334, doing, failure);
    free(encoded);
    if (!good) {
        return false;
    }
    encoded = mail_base64_of(password, strlen(password));
    good = mail_command(connection, encoded, 235, doing, failure);
    free(encoded);
    return good;
}

// ----- The message -------------------------------------------------------------------

static bool mail_has_line_break(const char *text) {
    return strpbrk(text, "\r\n") != NULL;
}

static bool mail_is_ascii(const char *text) {
    for (const unsigned char *at = (const unsigned char *)text; *at != '\0'; at++) {
        if (*at >= 0x80) {
            return false;
        }
    }
    return true;
}

static char *mail_trim(const char *start, const char *end) {
    while (start < end && isspace((unsigned char)*start)) {
        start++;
    }
    while (end > start && isspace((unsigned char)end[-1])) {
        end--;
    }
    return strndup(start, (size_t)(end - start));
}

// Splits "Name <box@host>" (or a bare "box@host") into its name (maybe
// empty, quotes removed) and its address. False when it is not an address.
static bool mail_parse_address(const char *text, char **name, char **address) {
    const char *open = strrchr(text, '<');
    if (open != NULL) {
        const char *close = strchr(open, '>');
        if (close == NULL) {
            return false;
        }
        char *rest = mail_trim(close + 1, close + strlen(close));
        bool empty = rest[0] == '\0';
        free(rest);
        if (!empty) {
            return false;
        }
        *name = mail_trim(text, open);
        size_t length = strlen(*name);
        if (length >= 2 && (*name)[0] == '"' && (*name)[length - 1] == '"') {
            memmove(*name, *name + 1, length - 2);
            (*name)[length - 2] = '\0';
        }
        *address = mail_trim(open + 1, close);
    } else {
        *name = strdup("");
        *address = mail_trim(text, text + strlen(text));
    }
    const char *at = strchr(*address, '@');
    bool good = at != NULL && at != *address && at[1] != '\0' && strchr(at + 1, '@') == NULL &&
                strpbrk(*address, " \t<>,;\"()[]\\") == NULL;
    if (!good) {
        free(*name);
        free(*address);
    }
    return good;
}

// Text for a header, as one or more RFC 2047 encoded words when it is not
// plain ASCII, each under 76 characters, folded onto lines of their own.
static void mail_encoded_words(MailText *out, const char *text) {
    if (mail_is_ascii(text)) {
        mail_add_c(out, text);
        return;
    }
    size_t length = strlen(text);
    size_t at = 0;
    bool first = true;
    while (at < length) {
        // 45 bytes give 60 characters of base64; never split a character.
        size_t take = length - at < 45 ? length - at : 45;
        while (take > 0 && at + take < length &&
               ((unsigned char)text[at + take] & 0xC0) == 0x80) {
            take--;
        }
        char *encoded = mail_base64_of(text + at, take);
        if (!first) {
            mail_add_c(out, "\r\n ");
        }
        mail_add_c(out, "=?UTF-8?B?");
        mail_add_c(out, encoded);
        mail_add_c(out, "?=");
        free(encoded);
        first = false;
        at += take;
    }
}

// A display name that needs no encoding is quoted when it holds characters
// with a meaning in addresses.
static void mail_add_address(MailText *out, const char *name, const char *address) {
    if (name[0] != '\0') {
        if (!mail_is_ascii(name)) {
            mail_encoded_words(out, name);
        } else if (strpbrk(name, "()<>[]:;@\\,.\"") != NULL) {
            mail_add_c(out, "\"");
            for (const char *at = name; *at != '\0'; at++) {
                if (*at == '"' || *at == '\\') {
                    mail_add(out, "\\", 1);
                }
                mail_add(out, at, 1);
            }
            mail_add_c(out, "\"");
        } else {
            mail_add_c(out, name);
        }
        mail_add_c(out, " <");
        mail_add_c(out, address);
        mail_add_c(out, ">");
    } else {
        mail_add_c(out, address);
    }
}

typedef struct MailAddresses {
    char **names;
    char **addresses;
    size_t count;
} MailAddresses;

static void mail_addresses_free(MailAddresses *list) {
    for (size_t index = 0; index < list->count; index++) {
        free(list->names[index]);
        free(list->addresses[index]);
    }
    free(list->names);
    free(list->addresses);
    list->count = 0;
}

// The addresses of a field, one per line.
static bool mail_address_list(const char *text, const char *role, MailAddresses *list,
                              MailFailure *failure) {
    const char *line = text;
    while (*line != '\0') {
        const char *end = strchr(line, '\n');
        size_t length = end == NULL ? strlen(line) : (size_t)(end - line);
        char *one = strndup(line, length);
        char *name, *address;
        if (strchr(one, '\r') != NULL) {
            mail_fail(failure, 0, "the %s address \"%s\" has a line break", role, one);
            free(one);
            return false;
        }
        if (!mail_parse_address(one, &name, &address)) {
            mail_fail(failure, 0, "the %s address \"%s\" is not an email address", role, one);
            free(one);
            return false;
        }
        free(one);
        list->names = realloc(list->names, (list->count + 1) * sizeof(char *));
        list->addresses = realloc(list->addresses, (list->count + 1) * sizeof(char *));
        list->names[list->count] = name;
        list->addresses[list->count] = address;
        list->count++;
        line += length + (end == NULL ? 0 : 1);
    }
    return true;
}

static void mail_header_addresses(MailText *out, const char *header, MailAddresses *list) {
    if (list->count == 0) {
        return;
    }
    mail_add_c(out, header);
    mail_add_c(out, ": ");
    for (size_t index = 0; index < list->count; index++) {
        if (index > 0) {
            mail_add_c(out, ",\r\n ");
        }
        mail_add_address(out, list->names[index], list->addresses[index]);
    }
    mail_add_c(out, "\r\n");
}

// A body part in quoted-printable, lines ending in CRLF and at most 76
// characters long.
static void mail_quoted_printable(MailText *out, const char *text) {
    static const char hex[] = "0123456789ABCDEF";
    size_t column = 0;
    for (const unsigned char *at = (const unsigned char *)text; *at != '\0'; at++) {
        if (*at == '\r' && at[1] == '\n') {
            continue;
        }
        if (*at == '\n' || *at == '\r') {
            mail_add_c(out, "\r\n");
            column = 0;
            continue;
        }
        char piece[3];
        size_t size;
        bool before_break = at[1] == '\n' || at[1] == '\r' || at[1] == '\0';
        if ((*at >= 33 && *at <= 126 && *at != '=') ||
            ((*at == ' ' || *at == '\t') && !before_break)) {
            piece[0] = (char)*at;
            size = 1;
        } else {
            piece[0] = '=';
            piece[1] = hex[*at >> 4];
            piece[2] = hex[*at & 15];
            size = 3;
        }
        if (column + size > 75) {
            mail_add_c(out, "=\r\n");
            column = 0;
        }
        // A line that starts with a dot is written as is; the dot is doubled
        // when the data is sent.
        mail_add(out, piece, size);
        column += size;
    }
}

static void mail_part(MailText *out, const char *type, const char *body) {
    mail_add_c(out, "Content-Type: ");
    mail_add_c(out, type);
    mail_add_c(out, "; charset=utf-8\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n");
    mail_quoted_printable(out, body);
    mail_add_c(out, "\r\n");
}

static void mail_random_hex(char *out, size_t bytes) {
    unsigned char random[32];
    if (bytes > sizeof random) {
        bytes = sizeof random;
    }
    if (destrier_random_bytes(random, bytes) != 0) {
        for (size_t index = 0; index < bytes; index++) {
            random[index] = (unsigned char)rand();
        }
    }
    for (size_t index = 0; index < bytes; index++) {
        snprintf(out + index * 2, 3, "%02x", random[index]);
    }
}

// ----- Sending -------------------------------------------------------------------------

enum {
    MAIL_HOST,
    MAIL_PORT,
    MAIL_SECURITY,
    MAIL_USER,
    MAIL_PASSWORD,
    MAIL_ROOTS,
    MAIL_MILLISECONDS,
    MAIL_SENDER,
    MAIL_TO,
    MAIL_CC,
    MAIL_BCC,
    MAIL_REPLY_TO,
    MAIL_SUBJECT,
    MAIL_TEXT,
    MAIL_HTML,
    MAIL_HAS_HTML,
    MAIL_HEADERS,
    // The session (`mailer.connect()`) to send through, or empty.
    MAIL_SESSION,
    // Four lines per attached file: its name, its media type, "inline" when
    // the HTML shows it (else nothing), and its bytes in base64.
    MAIL_FILES,
    MAIL_FIELD_COUNT,
};

// A boundary between parts, which no part's text can hold: `=_` appears in
// neither quoted-printable nor base64.
static void mail_boundary(char out[80]) {
    strcpy(out, "=_destrier_");
    mail_random_hex(out + strlen(out), 12);
}

static void mail_multipart(MailText *out, const char *kind, const char *boundary) {
    mail_add_c(out, "Content-Type: multipart/");
    mail_add_c(out, kind);
    mail_add_c(out, "; boundary=\"");
    mail_add_c(out, boundary);
    mail_add_c(out, "\"\r\n\r\n");
}

// A line between parts, or after the last one.
static void mail_divide(MailText *out, const char *boundary, bool last) {
    mail_add_c(out, "--");
    mail_add_c(out, boundary);
    mail_add_c(out, last ? "--\r\n" : "\r\n");
}

// The text, with the HTML beside it when there is one.
static void mail_texts(MailText *out, char **fields) {
    if (fields[MAIL_HAS_HTML][0] == '\0') {
        mail_part(out, "text/plain", fields[MAIL_TEXT]);
        return;
    }
    char boundary[80];
    mail_boundary(boundary);
    mail_multipart(out, "alternative", boundary);
    mail_divide(out, boundary, false);
    mail_part(out, "text/plain", fields[MAIL_TEXT]);
    mail_divide(out, boundary, false);
    mail_part(out, "text/html", fields[MAIL_HTML]);
    mail_divide(out, boundary, true);
}

// A file's name as a header's parameter: quoted, or percent-encoded when it
// is not plain ASCII (RFC 2231).
static void mail_file_name(MailText *out, const char *name) {
    if (mail_is_ascii(name)) {
        mail_add_c(out, "filename=\"");
        for (const char *at = name; *at != '\0'; at++) {
            if (*at == '"' || *at == '\\') {
                mail_add(out, "\\", 1);
            }
            mail_add(out, at, 1);
        }
        mail_add_c(out, "\"");
        return;
    }
    mail_add_c(out, "filename*=UTF-8''");
    for (const unsigned char *at = (const unsigned char *)name; *at != '\0'; at++) {
        bool plain = (*at >= '0' && *at <= '9') || (*at >= 'A' && *at <= 'Z') ||
                     (*at >= 'a' && *at <= 'z') || *at == '.' || *at == '-' || *at == '_';
        char piece[4];
        snprintf(piece, sizeof piece, plain ? "%c" : "%%%02X", *at);
        mail_add_c(out, piece);
    }
}

// Writes the attached files that are inline, or those that are not, each
// after a divider; with `out` NULL, only counts them.
static size_t mail_files(MailText *out, const char *files, bool inlined, const char *boundary) {
    size_t count = 0;
    const char *at = files;
    while (*at != '\0') {
        const char *lines[4];
        size_t lengths[4];
        for (int index = 0; index < 4; index++) {
            lines[index] = at;
            lengths[index] = strcspn(at, "\n");
            at += lengths[index];
            if (*at == '\n') {
                at++;
            }
        }
        if ((lengths[2] > 0) != inlined) {
            continue;
        }
        count++;
        if (out == NULL) {
            continue;
        }
        char *name = strndup(lines[0], lengths[0]);
        mail_divide(out, boundary, false);
        mail_add_c(out, "Content-Type: ");
        mail_add(out, lines[1], lengths[1]);
        mail_add_c(out, "\r\nContent-Transfer-Encoding: base64\r\nContent-Disposition: ");
        mail_add_c(out, inlined ? "inline; " : "attachment; ");
        mail_file_name(out, name);
        if (inlined) {
            mail_add_c(out, "\r\nContent-ID: <");
            mail_add_c(out, name);
            mail_add_c(out, ">");
        }
        mail_add_c(out, "\r\n\r\n");
        for (size_t done = 0; done < lengths[3]; done += 76) {
            size_t take = lengths[3] - done < 76 ? lengths[3] - done : 76;
            mail_add(out, lines[3] + done, take);
            mail_add_c(out, "\r\n");
        }
        free(name);
    }
    return count;
}

// The texts with the pictures the HTML shows, then the attached files.
static void mail_body(MailText *out, char **fields) {
    const char *files = fields[MAIL_FILES];
    char mixed[80], related[80];
    bool attached = mail_files(NULL, files, false, NULL) > 0;
    bool shown = mail_files(NULL, files, true, NULL) > 0;
    if (attached) {
        mail_boundary(mixed);
        mail_multipart(out, "mixed", mixed);
        mail_divide(out, mixed, false);
    }
    if (shown) {
        mail_boundary(related);
        mail_multipart(out, "related", related);
        mail_divide(out, related, false);
    }
    mail_texts(out, fields);
    if (shown) {
        mail_files(out, files, true, related);
        mail_divide(out, related, true);
    }
    if (attached) {
        mail_files(out, files, false, mixed);
        mail_divide(out, mixed, true);
    }
}

// The message's text, headers and body, before dots are doubled.
static bool mail_compose(char **fields, MailAddresses *sender, MailAddresses *to,
                         MailAddresses *cc, MailAddresses *reply_to, MailText *out,
                         MailFailure *failure) {
    if (mail_has_line_break(fields[MAIL_SUBJECT])) {
        return mail_fail(failure, 0, "the subject has a line break");
    }
    // Headers of the program's own: "Name: value" lines.
    const char *line = fields[MAIL_HEADERS];
    while (*line != '\0') {
        const char *end = strchr(line, '\n');
        size_t length = end == NULL ? strlen(line) : (size_t)(end - line);
        const char *colon = memchr(line, ':', length);
        bool good = colon != NULL && colon > line;
        for (const char *at = line; good && at < colon; at++) {
            good = *at > 32 && *at < 127;
        }
        for (const char *at = line; good && at < line + length; at++) {
            good = *at != '\r';
        }
        if (!good) {
            return mail_fail(failure, 0, "the header \"%.*s\" is not a header", (int)length,
                             line);
        }
        line += length + (end == NULL ? 0 : 1);
    }

    char date[64];
    time_t now = time(NULL);
    struct tm parts;
    gmtime_r(&now, &parts);
    strftime(date, sizeof date, "%a, %d %b %Y %H:%M:%S +0000", &parts);
    mail_add_c(out, "Date: ");
    mail_add_c(out, date);
    mail_add_c(out, "\r\n");
    mail_header_addresses(out, "From", sender);
    mail_header_addresses(out, "To", to);
    mail_header_addresses(out, "Cc", cc);
    mail_header_addresses(out, "Reply-To", reply_to);
    mail_add_c(out, "Subject: ");
    mail_encoded_words(out, fields[MAIL_SUBJECT]);
    mail_add_c(out, "\r\n");
    char random[65];
    mail_random_hex(random, 16);
    const char *domain = strchr(sender->addresses[0], '@') + 1;
    mail_add_c(out, "Message-ID: <");
    mail_add_c(out, random);
    mail_add_c(out, "@");
    mail_add_c(out, domain);
    mail_add_c(out, ">\r\nMIME-Version: 1.0\r\n");
    line = fields[MAIL_HEADERS];
    while (*line != '\0') {
        const char *end = strchr(line, '\n');
        size_t length = end == NULL ? strlen(line) : (size_t)(end - line);
        mail_add(out, line, length);
        mail_add_c(out, "\r\n");
        line += length + (end == NULL ? 0 : 1);
    }
    mail_body(out, fields);
    return true;
}

// Sends the message's data with dots at the start of a line doubled,
// without the line that ends it.
static bool mail_send_data(MailConnection *connection, const char *data, size_t length) {
    MailText out = {0};
    mail_add(&out, "", 0);
    bool line_start = true;
    for (size_t index = 0; index < length; index++) {
        if (line_start && data[index] == '.') {
            mail_add(&out, ".", 1);
        }
        mail_add(&out, data + index, 1);
        line_start = data[index] == '\n';
    }
    bool good = mail_send_bytes(connection, out.bytes, out.length);
    free(out.bytes);
    return good;
}

// Sends the line that ends the data; gives the server's reply (to free) or
// fails.
static bool mail_finish(MailConnection *connection, char **reply, MailFailure *failure) {
    if (!mail_send_bytes(connection, ".\r\n", 3)) {
        return mail_fail(failure, 0, "sending the message: the connection was lost");
    }
    int code = mail_reply(connection, reply);
    if (code / 100 != 2) {
        mail_refused(failure, "sending the message", code, *reply);
        free(*reply);
        *reply = NULL;
        return false;
    }
    return true;
}

// Says goodbye to the server and closes the connection.
static void mail_quit(MailConnection *connection) {
    if (connection->socket >= 0) {
        mail_send_line(connection, "QUIT");
    }
    mail_close(connection);
}

static _Thread_local MailConnection *mail_held = NULL;

// Connects to the server of `fields` and signs in. Gives the open
// connection, or NULL with `failure` set.
static MailConnection *mail_open(char **fields, MailFailure *failure) {
    const char *security = fields[MAIL_SECURITY];
    bool tls = strcmp(security, "tls") == 0;
    bool starttls = strcmp(security, "starttls") == 0;
    const char *port = fields[MAIL_PORT][0] != '\0' ? fields[MAIL_PORT]
                       : tls                        ? "465"
                       : starttls                   ? "587"
                                                    : "25";
    int64_t milliseconds = strtoll(fields[MAIL_MILLISECONDS], NULL, 10);
    if (milliseconds <= 0) {
        milliseconds = 30000;
    }
    MailConnection *connection = calloc(1, sizeof(MailConnection));
    connection->socket = -1;
    connection->host = strdup(fields[MAIL_HOST]);
    bool good = mail_connect(connection, fields[MAIL_HOST], port, milliseconds, failure);
    if (good && tls) {
        good = mail_tls(connection, fields[MAIL_ROOTS], failure);
    }
    if (good) {
        char *reply = NULL;
        int code = mail_reply(connection, &reply);
        if (code != 220) {
            good = mail_refused(failure, "connecting to the mail server", code, reply);
        }
        free(reply);
    }
    good = good && mail_hello(connection, failure);
    if (good && starttls) {
        if (!connection->starttls) {
            good = mail_fail(failure, 0,
                             "the mail server %s does not offer STARTTLS; use Security.Tls, "
                             "or Security.Plain for a server on this machine or network",
                             fields[MAIL_HOST]);
        } else {
            good = mail_command(connection, "STARTTLS", 220, "starting TLS", failure) &&
                   mail_tls(connection, fields[MAIL_ROOTS], failure) &&
                   mail_hello(connection, failure);
        }
    }
    if (good && fields[MAIL_USER][0] != '\0') {
        if (connection->tls == NULL && !mail_is_loopback(connection->socket)) {
            good = mail_fail(failure, 0,
                             "the password would go to %s unencrypted; use Security.StartTls "
                             "or Security.Tls",
                             fields[MAIL_HOST]);
        } else {
            good = mail_sign_in(connection, fields[MAIL_USER], fields[MAIL_PASSWORD], failure);
        }
    }
    if (!good) {
        mail_quit(connection);
        return NULL;
    }
    return connection;
}

// Sends everything but the end of the data: over `reused` when given (a
// session's connection, left open on failure after a RSET), else over a
// new connection. Gives the connection, or NULL with `failure` set.
static MailConnection *mail_start(char **fields, MailConnection *reused, MailFailure *failure) {
    MailAddresses sender = {0}, to = {0}, cc = {0}, bcc = {0}, reply_to = {0};
    MailConnection *connection = NULL;
    MailText message = {0};
    bool good = mail_address_list(fields[MAIL_SENDER], "sender", &sender, failure) &&
                mail_address_list(fields[MAIL_TO], "to", &to, failure) &&
                mail_address_list(fields[MAIL_CC], "cc", &cc, failure) &&
                mail_address_list(fields[MAIL_BCC], "bcc", &bcc, failure) &&
                mail_address_list(fields[MAIL_REPLY_TO], "reply-to", &reply_to, failure);
    if (good && sender.count != 1) {
        good = mail_fail(failure, 0, "a message has one sender address");
    }
    if (good && to.count + cc.count + bcc.count == 0) {
        good = mail_fail(failure, 0, "a message needs at least one address in to, cc or bcc");
    }
    if (good) {
        good = mail_compose(fields, &sender, &to, &cc, &reply_to, &message, failure);
    }
    if (good) {
        connection = reused != NULL ? reused : mail_open(fields, failure);
        good = connection != NULL;
    }
    bool international = !mail_is_ascii(fields[MAIL_SENDER]) ||
                         !mail_is_ascii(fields[MAIL_TO]) || !mail_is_ascii(fields[MAIL_CC]) ||
                         !mail_is_ascii(fields[MAIL_BCC]);
    // Only addresses need SMTPUTF8: names are encoded in the headers.
    bool utf8_addresses = false;
    MailAddresses *all[] = {&sender, &to, &cc, &bcc};
    for (size_t list = 0; international && list < 4; list++) {
        for (size_t index = 0; index < all[list]->count; index++) {
            utf8_addresses = utf8_addresses || !mail_is_ascii(all[list]->addresses[index]);
        }
    }
    if (good && utf8_addresses && !connection->smtputf8) {
        good = mail_fail(failure, 0,
                         "the mail server does not take addresses with non-ASCII characters");
    }
    if (good) {
        MailText command = {0};
        mail_add_c(&command, "MAIL FROM:<");
        mail_add_c(&command, sender.addresses[0]);
        mail_add_c(&command, ">");
        if (utf8_addresses) {
            mail_add_c(&command, " SMTPUTF8");
        }
        good = mail_command(connection, command.bytes, 2, "giving the sender", failure);
        free(command.bytes);
    }
    MailAddresses *recipients[] = {&to, &cc, &bcc};
    for (size_t list = 0; good && list < 3; list++) {
        for (size_t index = 0; good && index < recipients[list]->count; index++) {
            const char *address = recipients[list]->addresses[index];
            MailText command = {0};
            mail_add_c(&command, "RCPT TO:<");
            mail_add_c(&command, address);
            mail_add_c(&command, ">");
            char doing[600];
            snprintf(doing, sizeof doing, "giving the recipient %s", address);
            good = mail_command(connection, command.bytes, 2, doing, failure);
            free(command.bytes);
        }
    }
    good = good && mail_command(connection, "DATA", 354, "starting the message", failure);
    if (good && !mail_send_data(connection, message.bytes, message.length)) {
        good = mail_fail(failure, 0, "sending the message: the connection was lost");
    }
    free(message.bytes);
    mail_addresses_free(&sender);
    mail_addresses_free(&to);
    mail_addresses_free(&cc);
    mail_addresses_free(&bcc);
    mail_addresses_free(&reply_to);
    if (!good && connection != NULL) {
        if (connection == reused) {
            // The session stays: the half-made message goes.
            mail_send_line(connection, "RSET");
            char *reply = NULL;
            mail_reply(connection, &reply);
            free(reply);
        } else {
            mail_quit(connection);
        }
        connection = NULL;
    }
    return connection;
}

// Sessions (`mailer.connect()`): one connection kept open for many
// messages, by number from 1. Sends keep their source order, so a session
// is used by one send at a time; the lock guards the table.
typedef struct {
    MailConnection *connection;
    bool open;
} MailSession;

static pthread_mutex_t mail_sessions_lock = PTHREAD_MUTEX_INITIALIZER;
static MailSession *mail_sessions = NULL;
static size_t mail_session_count = 0;

static MailSession *mail_session(const char *number_text) {
    long number = strtol(number_text, NULL, 10);
    if (number < 1 || (size_t)number > mail_session_count || !mail_sessions[number - 1].open) {
        return NULL;
    }
    return &mail_sessions[number - 1];
}

// Sends one message: through the session's connection when there is one
// and the code is not in an atomic group (where each message holds a
// connection of its own until the commit). A session whose connection was
// lost connects again once.
static void mail_send(char **fields, MailText *out, MailFailure *failure) {
    MailSession *session = NULL;
    if (current_group == NULL && fields[MAIL_SESSION][0] != '\0') {
        pthread_mutex_lock(&mail_sessions_lock);
        session = mail_session(fields[MAIL_SESSION]);
        pthread_mutex_unlock(&mail_sessions_lock);
    }
    if (session != NULL) {
        MailConnection *connection = mail_start(fields, session->connection, failure);
        if (connection == NULL && failure->code == 0 && strstr(failure->message, "lost") != NULL) {
            mail_close(session->connection);
            session->connection = mail_open(fields, failure);
            if (session->connection == NULL) {
                session->open = false;
                return;
            }
            failure->message[0] = '\0';
            connection = mail_start(fields, session->connection, failure);
        }
        if (connection == NULL) {
            return;
        }
        char *reply = NULL;
        if (mail_finish(connection, &reply, failure)) {
            mail_field_c(out, "ok");
            mail_field_c(out, reply);
        }
        free(reply);
        return;
    }
    MailConnection *connection = mail_start(fields, NULL, failure);
    if (connection != NULL && current_group != NULL) {
        // Held until the outermost group commits.
        connection->group = current_group;
        connection->next = mail_held;
        mail_held = connection;
        mail_field_c(out, "ok");
        mail_field_c(out, "");
    } else if (connection != NULL) {
        char *reply = NULL;
        if (mail_finish(connection, &reply, failure)) {
            mail_field_c(out, "ok");
            mail_field_c(out, reply);
        }
        free(reply);
        mail_quit(connection);
    }
}

// Opens a session: connects and signs in now, so that a wrong password
// fails here.
static void mail_connect_session(char **fields, MailText *out, MailFailure *failure) {
    MailConnection *connection = mail_open(fields, failure);
    if (connection == NULL) {
        return;
    }
    pthread_mutex_lock(&mail_sessions_lock);
    mail_sessions = realloc(mail_sessions, (mail_session_count + 1) * sizeof(MailSession));
    if (mail_sessions == NULL) {
        abort();
    }
    mail_sessions[mail_session_count] = (MailSession){.connection = connection, .open = true};
    size_t number = ++mail_session_count;
    pthread_mutex_unlock(&mail_sessions_lock);
    char text[32];
    snprintf(text, sizeof text, "%zu", number);
    mail_field_c(out, "ok");
    mail_field_c(out, text);
}

static void mail_close_session(char **fields, MailText *out) {
    pthread_mutex_lock(&mail_sessions_lock);
    MailSession *session = mail_session(fields[MAIL_SESSION]);
    MailConnection *connection = NULL;
    if (session != NULL) {
        session->open = false;
        connection = session->connection;
        session->connection = NULL;
    }
    pthread_mutex_unlock(&mail_sessions_lock);
    if (connection != NULL) {
        mail_quit(connection);
    }
    mail_field_c(out, "ok");
    mail_field_c(out, "");
}

String *destrier_mail_run(String *operation, String *arguments) {
    MailText out = {0};
    mail_add(&out, "", 0);
    char *fields[MAIL_FIELD_COUNT] = {0};
    size_t count = mail_fields(arguments->bytes, (size_t)arguments->length, fields,
                               MAIL_FIELD_COUNT);
    for (size_t index = count; index < MAIL_FIELD_COUNT; index++) {
        fields[index] = strdup("");
    }
    MailFailure failure = {0, ""};
    if (strcmp(operation->bytes, "send") == 0) {
        mail_send(fields, &out, &failure);
    } else if (strcmp(operation->bytes, "connect") == 0) {
        mail_connect_session(fields, &out, &failure);
    } else if (strcmp(operation->bytes, "close") == 0) {
        mail_close_session(fields, &out);
    } else {
        mail_fail(&failure, 0, "mail: unknown operation %s", operation->bytes);
    }
    if (out.length == 0) {
        char code[16] = "";
        if (failure.code != 0) {
            snprintf(code, sizeof code, "%d", failure.code);
        }
        mail_field_c(&out, "error");
        mail_field_c(&out, code);
        mail_field_c(&out, failure.message);
    }
    for (size_t index = 0; index < MAIL_FIELD_COUNT; index++) {
        free(fields[index]);
    }
    String *result = destrier_string_new(out.bytes, (int64_t)out.length);
    free(out.bytes);
    return result;
}

// An atomic group ended: its held mail moves to the group around it, is
// delivered (the outermost group committed), or is dropped (it failed).
static void mail_group_done(Group *group, Group *parent, bool committed) {
    MailConnection **slot = &mail_held;
    while (*slot != NULL) {
        MailConnection *held = *slot;
        if (held->group != group) {
            slot = &held->next;
            continue;
        }
        if (committed && parent != NULL) {
            held->group = parent;
            slot = &held->next;
            continue;
        }
        *slot = held->next;
        if (committed) {
            char *reply = NULL;
            MailFailure failure = {0, ""};
            if (!mail_finish(held, &reply, &failure)) {
                fprintf(stderr, "mail: a message to send after an atomic block was refused: %s\n",
                        failure.message);
            } else {
                mail_send_line(held, "QUIT");
            }
            free(reply);
        }
        // Closing without the end of the data drops the message.
        mail_close(held);
    }
}
