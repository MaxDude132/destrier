// The runtime's security part: password hashes, random tokens, sealed
// tokens and HMAC signatures, for the `security` module. Included in the
// runtime (with -DDESTRIER_SECURITY) for programs that use it, and linked with
// the bundled libraries, which hold Argon2id and Mbed TLS.
//
// The module calls `destrier_security_run` with an operation's name and its
// arguments as fields (each its length in characters, `:`, then the text),
// and gets fields back: "ok" and the results, or "error" and why.

int destrier_random_bytes(unsigned char *out, size_t length);
bool destrier_utf8_valid(const char *bytes, size_t length);
void destrier_sha256(const unsigned char *input, size_t length, unsigned char out[32]);
size_t destrier_digest(const char *name, const unsigned char *key, size_t key_length, bool keyed,
                       const unsigned char *input, size_t length, unsigned char out[64]);
void destrier_hmac_sha256(const unsigned char *key, size_t key_length, const unsigned char *input,
                        size_t length, unsigned char out[32]);
long destrier_key_sign(const char *pem, size_t pem_length, const unsigned char *input,
                       size_t length, unsigned char *out, size_t room, const char **problem);
int destrier_web_push_keys(unsigned char public_key[65], unsigned char private_key[32]);
int destrier_web_push_sign(const unsigned char private_key[32], const unsigned char *input,
                           size_t length, unsigned char out[64]);
int destrier_key_verify(const unsigned char public_key[65], const unsigned char *input,
                        size_t length, const unsigned char signature[64]);
int destrier_web_push_seal(const unsigned char browser[65], const unsigned char secret[16],
                           const unsigned char *input, size_t length, unsigned char *out);
int destrier_aes_gcm_seal(const unsigned char key[32], const unsigned char nonce[12],
                        const unsigned char *input, size_t length, unsigned char *out);
int destrier_aes_gcm_open(const unsigned char key[32], const unsigned char nonce[12],
                        const unsigned char *input, size_t length, unsigned char *out);
int destrier_argon2id(const unsigned char *password, size_t password_length,
                    const unsigned char *salt, size_t salt_length, const unsigned char *secret,
                    size_t secret_length, const unsigned char *data, size_t data_length,
                    uint32_t passes, uint32_t memory_kib, uint32_t lanes, unsigned char *tag,
                    uint32_t tag_length);

// The cost of new password hashes: OWASP's first Argon2id setting (19 MiB,
// two passes, one lane).
#define SECURITY_MEMORY_KIB 19456
#define SECURITY_PASSES 2
#define SECURITY_LANES 1

typedef struct SecurityText {
    char *bytes;
    size_t length;
    size_t capacity;
} SecurityText;

static void security_add(SecurityText *text, const char *bytes, size_t length) {
    if (text->length + length + 1 > text->capacity) {
        size_t capacity = text->capacity == 0 ? 64 : text->capacity;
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

static size_t security_characters(const char *bytes, size_t length) {
    size_t count = 0;
    for (size_t index = 0; index < length; index++) {
        if (((unsigned char)bytes[index] & 0xC0) != 0x80) {
            count++;
        }
    }
    return count;
}

static void security_field(SecurityText *text, const char *bytes, size_t length) {
    char size[32];
    int written = snprintf(size, sizeof size, "%zu:", security_characters(bytes, length));
    security_add(text, size, (size_t)written);
    security_add(text, bytes, length);
}

static void security_field_c(SecurityText *text, const char *bytes) {
    security_field(text, bytes, strlen(bytes));
}

// The fields of `bytes`, at most `room`; gives how many. Each points into
// `bytes`, with its length in bytes.
static size_t security_fields(const char *bytes, size_t length, const char **starts,
                              size_t *lengths, size_t room) {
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
        starts[count] = start;
        lengths[count] = (size_t)(stop - start);
        count++;
        at = stop;
    }
    return count;
}

// ----- Base64 ---------------------------------------------------------------------------

static const char security_alphabet[] =
    "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
static const char security_url_alphabet[] =
    "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

// Base64 without padding, in the URL alphabet when `url`.
static void security_base64(SecurityText *text, const unsigned char *bytes, size_t length,
                            bool url) {
    const char *alphabet = url ? security_url_alphabet : security_alphabet;
    for (size_t index = 0; index < length; index += 3) {
        uint32_t group = (uint32_t)bytes[index] << 16;
        if (index + 1 < length) {
            group |= (uint32_t)bytes[index + 1] << 8;
        }
        if (index + 2 < length) {
            group |= bytes[index + 2];
        }
        char out[4] = {alphabet[(group >> 18) & 63], alphabet[(group >> 12) & 63],
                       alphabet[(group >> 6) & 63], alphabet[group & 63]};
        size_t count = length - index >= 3 ? 4 : length - index + 1;
        security_add(text, out, count);
    }
}

// Decodes base64 in either alphabet, padded or not, into a new buffer;
// NULL when it is not base64.
static unsigned char *security_unbase64(const char *bytes, size_t length, size_t *out_length) {
    while (length > 0 && bytes[length - 1] == '=') {
        length--;
    }
    if (length % 4 == 1) {
        return NULL;
    }
    unsigned char *out = malloc(length * 3 / 4 + 3);
    if (out == NULL) {
        abort();
    }
    size_t written = 0;
    uint32_t group = 0;
    int bits = 0;
    for (size_t index = 0; index < length; index++) {
        char c = bytes[index];
        int value;
        if (c >= 'A' && c <= 'Z') {
            value = c - 'A';
        } else if (c >= 'a' && c <= 'z') {
            value = c - 'a' + 26;
        } else if (c >= '0' && c <= '9') {
            value = c - '0' + 52;
        } else if (c == '+' || c == '-') {
            value = 62;
        } else if (c == '/' || c == '_') {
            value = 63;
        } else {
            free(out);
            return NULL;
        }
        group = (group << 6) | (uint32_t)value;
        bits += 6;
        if (bits >= 8) {
            bits -= 8;
            out[written++] = (unsigned char)(group >> bits);
        }
    }
    *out_length = written;
    return out;
}

static bool security_same(const unsigned char *a, const unsigned char *b, size_t length) {
    unsigned char difference = 0;
    for (size_t index = 0; index < length; index++) {
        difference |= a[index] ^ b[index];
    }
    return difference == 0;
}

// ----- Operations ------------------------------------------------------------------------

static void security_hash_password(SecurityText *out, const char *password, size_t length) {
    unsigned char salt[16];
    unsigned char tag[32];
    if (destrier_random_bytes(salt, sizeof salt) != 0 ||
        destrier_argon2id((const unsigned char *)password, length, salt, sizeof salt, NULL, 0, NULL,
                        0, SECURITY_PASSES, SECURITY_MEMORY_KIB, SECURITY_LANES, tag,
                        sizeof tag) != 0) {
        security_field_c(out, "error");
        security_field_c(out, "cannot hash the password");
        return;
    }
    SecurityText phc = {0};
    char head[96];
    int written = snprintf(head, sizeof head, "$argon2id$v=19$m=%d,t=%d,p=%d$",
                           SECURITY_MEMORY_KIB, SECURITY_PASSES, SECURITY_LANES);
    security_add(&phc, head, (size_t)written);
    security_base64(&phc, salt, sizeof salt, false);
    security_add(&phc, "$", 1);
    security_base64(&phc, tag, sizeof tag, false);
    security_field_c(out, "ok");
    security_field(out, phc.bytes, phc.length);
    free(phc.bytes);
}

// Whether `password` gives the PHC string `hash` ($argon2id$v=19$m=,t=,p=$salt$tag).
static bool security_verify_password(const char *password, size_t length, const char *hash,
                                     size_t hash_length) {
    char *copy = malloc(hash_length + 1);
    if (copy == NULL) {
        abort();
    }
    memcpy(copy, hash, hash_length);
    copy[hash_length] = '\0';
    unsigned memory = 0, passes = 0, lanes = 0;
    int consumed = 0;
    bool fits = sscanf(copy, "$argon2id$v=19$m=%u,t=%u,p=%u$%n", &memory, &passes, &lanes,
                       &consumed) == 3 &&
                consumed > 0;
    bool same = false;
    if (fits && memory <= 4u * 1024 * 1024 && passes <= 64 && lanes <= 64) {
        char *salt_text = copy + consumed;
        char *dollar = strchr(salt_text, '$');
        if (dollar != NULL) {
            size_t salt_length = 0, tag_length = 0;
            unsigned char *salt =
                security_unbase64(salt_text, (size_t)(dollar - salt_text), &salt_length);
            unsigned char *tag = security_unbase64(dollar + 1, strlen(dollar + 1), &tag_length);
            if (salt != NULL && tag != NULL && tag_length >= 4 && tag_length <= 64) {
                unsigned char computed[64];
                if (destrier_argon2id((const unsigned char *)password, length, salt, salt_length,
                                    NULL, 0, NULL, 0, passes, memory, lanes, computed,
                                    (uint32_t)tag_length) == 0) {
                    same = security_same(computed, tag, tag_length);
                }
            }
            free(salt);
            free(tag);
        }
    }
    free(copy);
    return same;
}

// The key sealed tokens use: derived from the program's secret.
static void security_key(const char *secret, size_t length, const char *purpose,
                         unsigned char key[32]) {
    destrier_hmac_sha256((const unsigned char *)secret, length, (const unsigned char *)purpose,
                       strlen(purpose), key);
}

// What the key of a sealed token is made for: a token sealed for one purpose
// does not open for another (spec item 458).
static void security_token_key(const char *secret, size_t length, const char *purpose,
                               size_t purpose_length, unsigned char key[32]) {
    SecurityText label = {0};
    security_add(&label, "destrier sealed token", strlen("destrier sealed token"));
    if (purpose_length > 0) {
        security_add(&label, ": ", 2);
        security_add(&label, purpose, purpose_length);
    }
    security_add(&label, "", 1);
    security_key(secret, length, label.bytes, key);
    free(label.bytes);
}

static void security_seal(SecurityText *out, const char *secret, size_t secret_length,
                          const char *purpose, size_t purpose_length,
                          const char *text, size_t length) {
    unsigned char key[32];
    security_token_key(secret, secret_length, purpose, purpose_length, key);
    unsigned char *sealed = malloc(12 + length + 16);
    if (sealed == NULL) {
        abort();
    }
    if (destrier_random_bytes(sealed, 12) != 0 ||
        destrier_aes_gcm_seal(key, sealed, (const unsigned char *)text, length, sealed + 12) != 0) {
        free(sealed);
        security_field_c(out, "error");
        security_field_c(out, "cannot seal the token");
        return;
    }
    SecurityText token = {0};
    security_base64(&token, sealed, 12 + length + 16, true);
    free(sealed);
    security_field_c(out, "ok");
    security_field(out, token.bytes == NULL ? "" : token.bytes, token.length);
    free(token.bytes);
}

static void security_unseal(SecurityText *out, const char *secret, size_t secret_length,
                            const char *purpose, size_t purpose_length,
                            const char *token, size_t length) {
    size_t sealed_length = 0;
    unsigned char *sealed = security_unbase64(token, length, &sealed_length);
    if (sealed == NULL || sealed_length < 12 + 16) {
        free(sealed);
        security_field_c(out, "error");
        security_field_c(out, "not a sealed token");
        return;
    }
    unsigned char key[32];
    security_token_key(secret, secret_length, purpose, purpose_length, key);
    size_t text_length = sealed_length - 12 - 16;
    unsigned char *text = malloc(text_length + 1);
    if (text == NULL) {
        abort();
    }
    if (destrier_aes_gcm_open(key, sealed, sealed + 12, text_length, text) != 0) {
        security_field_c(out, "error");
        security_field_c(out, "the token was not sealed with this secret, or was changed");
    } else {
        security_field_c(out, "ok");
        security_field(out, (const char *)text, text_length);
    }
    free(text);
    free(sealed);
}

static void security_hex(SecurityText *text, const unsigned char *bytes, size_t length) {
    static const char digits[] = "0123456789abcdef";
    for (size_t index = 0; index < length; index++) {
        char pair[2] = {digits[bytes[index] >> 4], digits[bytes[index] & 15]};
        security_add(text, pair, 2);
    }
}

// The digest of `data` with the algorithm named `algorithm` (sha256,
// sha3-512, md5...), or with "hmac:" before the name, its HMAC with
// `secret`, in lowercase hex; "" for an unknown algorithm. The `hashing`
// module's direct path: no fields to write or read.
String *destrier_hash_run(String *algorithm, String *secret, String *data) {
    const char *name = algorithm->bytes;
    bool keyed = strncmp(name, "hmac:", 5) == 0;
    if (keyed) {
        name += 5;
    }
    unsigned char digest[64];
    size_t size = destrier_digest(name, (const unsigned char *)secret->bytes,
                                  (size_t)secret->length, keyed,
                                  (const unsigned char *)data->bytes, (size_t)data->length,
                                  digest);
    static const char digits[] = "0123456789abcdef";
    char hex[129];
    for (size_t index = 0; index < size; index++) {
        hex[index * 2] = digits[digest[index] >> 4];
        hex[index * 2 + 1] = digits[digest[index] & 15];
    }
    return destrier_string_new(hex, (int64_t)size * 2);
}

// Texts kept for a while under a name, by `keep` and `kept`: the tokens
// the `push` module makes or gets, which servers want used again for their
// lifetime rather than made for every message.
typedef struct {
    char *name;
    char *text;
    size_t length;
    time_t until;
} SecurityKept;

static pthread_mutex_t security_kept_lock = PTHREAD_MUTEX_INITIALIZER;
static SecurityKept *security_kept = NULL;
static size_t security_kept_count = 0;

static char *security_copy(const char *start, size_t length) {
    char *copy = malloc(length + 1);
    if (copy != NULL) {
        memcpy(copy, start, length);
        copy[length] = '\0';
    }
    return copy;
}

static void security_keep(const char *name, size_t name_length, const char *text,
                          size_t length, long seconds) {
    pthread_mutex_lock(&security_kept_lock);
    SecurityKept *slot = NULL;
    for (size_t index = 0; index < security_kept_count && slot == NULL; index++) {
        if (strlen(security_kept[index].name) == name_length &&
            memcmp(security_kept[index].name, name, name_length) == 0) {
            slot = &security_kept[index];
            free(slot->text);
        }
    }
    if (slot == NULL) {
        SecurityKept *grown =
            realloc(security_kept, (security_kept_count + 1) * sizeof(SecurityKept));
        if (grown != NULL) {
            security_kept = grown;
            slot = &security_kept[security_kept_count++];
            slot->name = security_copy(name, name_length);
        }
    }
    if (slot != NULL) {
        slot->text = security_copy(text, length);
        slot->length = slot->text == NULL ? 0 : length;
        slot->until = time(NULL) + seconds;
    }
    pthread_mutex_unlock(&security_kept_lock);
}

// The text kept under `name`, while it lasts, into `out`; false when none.
static bool security_kept_text(const char *name, size_t name_length, SecurityText *out) {
    bool found = false;
    pthread_mutex_lock(&security_kept_lock);
    for (size_t index = 0; index < security_kept_count && !found; index++) {
        SecurityKept *slot = &security_kept[index];
        if (strlen(slot->name) == name_length && memcmp(slot->name, name, name_length) == 0 &&
            slot->text != NULL && time(NULL) < slot->until) {
            security_field_c(out, "ok");
            security_field(out, slot->text, slot->length);
            found = true;
        }
    }
    pthread_mutex_unlock(&security_kept_lock);
    return found;
}

static void security_field_base64(SecurityText *out, const unsigned char *bytes, size_t length) {
    SecurityText text = {0};
    security_base64(&text, bytes, length, true);
    security_field(out, text.bytes, text.length);
    free(text.bytes);
}

String *destrier_security_run(String *operation, String *arguments) {
    const char *starts[5] = {0};
    size_t lengths[5] = {0};
    size_t count = security_fields(arguments->bytes, (size_t)arguments->length, starts, lengths, 5);
    for (size_t index = count; index < 5; index++) {
        starts[index] = "";
        lengths[index] = 0;
    }
    SecurityText out = {0};
    const char *name = operation->bytes;
    if (strcmp(name, "hash_password") == 0) {
        security_hash_password(&out, starts[0], lengths[0]);
    } else if (strcmp(name, "verify_password") == 0) {
        bool same = security_verify_password(starts[0], lengths[0], starts[1], lengths[1]);
        security_field_c(&out, "ok");
        security_field_c(&out, same ? "true" : "false");
    } else if (strcmp(name, "random_token") == 0) {
        long size = strtol(starts[0], NULL, 10);
        if (size < 1 || size > 1024) {
            security_field_c(&out, "error");
            security_field_c(&out, "a token has 1 to 1024 bytes");
        } else {
            unsigned char bytes[1024];
            if (destrier_random_bytes(bytes, (size_t)size) != 0) {
                security_field_c(&out, "error");
                security_field_c(&out, "no random bytes");
            } else {
                SecurityText token = {0};
                security_base64(&token, bytes, (size_t)size, true);
                security_field_c(&out, "ok");
                security_field(&out, token.bytes, token.length);
                free(token.bytes);
            }
        }
    } else if (strcmp(name, "seal") == 0) {
        security_seal(&out, starts[0], lengths[0], starts[1], lengths[1], starts[2],
                      lengths[2]);
    } else if (strcmp(name, "unseal") == 0) {
        security_unseal(&out, starts[0], lengths[0], starts[1], lengths[1], starts[2],
                        lengths[2]);
    } else if (strcmp(name, "sign") == 0) {
        // HMAC-SHA256 of the text with the secret, in base64url.
        unsigned char signature[32];
        destrier_hmac_sha256((const unsigned char *)starts[0], lengths[0],
                           (const unsigned char *)starts[1], lengths[1], signature);
        SecurityText text = {0};
        security_base64(&text, signature, sizeof signature, true);
        security_field_c(&out, "ok");
        security_field(&out, text.bytes, text.length);
        free(text.bytes);
    } else if (strcmp(name, "same") == 0) {
        // Comparing in constant time.
        bool same = lengths[0] == lengths[1] &&
                    security_same((const unsigned char *)starts[0],
                                  (const unsigned char *)starts[1], lengths[0]);
        security_field_c(&out, "ok");
        security_field_c(&out, same ? "true" : "false");
    } else if (strcmp(name, "base64url") == 0) {
        SecurityText text = {0};
        security_base64(&text, (const unsigned char *)starts[0], lengths[0], true);
        security_field_c(&out, "ok");
        security_field(&out, text.bytes == NULL ? "" : text.bytes, text.length);
        free(text.bytes);
    } else if (strcmp(name, "unbase64") == 0) {
        size_t length = 0;
        unsigned char *bytes = security_unbase64(starts[0], lengths[0], &length);
        // Only text comes out: a value that is not UTF-8 is not one.
        bool text = bytes != NULL && destrier_utf8_valid((const char *)bytes, length);
        if (!text) {
            security_field_c(&out, "error");
            security_field_c(&out, "not base64 text");
        } else {
            security_field_c(&out, "ok");
            security_field(&out, (const char *)bytes, length);
        }
        free(bytes);
    } else if (strcmp(name, "digest") == 0 || strcmp(name, "hmac") == 0) {
        // The digest of the last field with the algorithm named by the
        // first (and, for `hmac`, the secret in the second), in lowercase
        // hex (spec item 147).
        // The data is not a field: it is every byte after the algorithm
        // (and the secret), so bytes that are not UTF-8 go whole.
        bool keyed = name[0] == 'h';
        size_t fields = keyed ? 2 : 1;
        security_fields(arguments->bytes, (size_t)arguments->length, starts, lengths, fields);
        const char *data = starts[fields - 1] + lengths[fields - 1];
        size_t data_length = (size_t)(arguments->bytes + arguments->length - data);
        char algorithm[16] = {0};
        memcpy(algorithm, starts[0], lengths[0] < 15 ? lengths[0] : 15);
        unsigned char digest[64];
        size_t size = destrier_digest(algorithm, (const unsigned char *)starts[1], lengths[1],
                                      keyed, (const unsigned char *)data, data_length, digest);
        if (size == 0) {
            security_field_c(&out, "error");
            security_field_c(&out, "unknown hash");
        } else {
            SecurityText hex = {0};
            security_hex(&hex, digest, size);
            security_field_c(&out, "ok");
            security_field(&out, hex.bytes, hex.length);
            free(hex.bytes);
        }
    } else if (strcmp(name, "uuid") == 0) {
        // A random UUID (version 4), or with version 7 one starting with
        // the Unix time in milliseconds (RFC 9562), so that they sort by
        // time.
        unsigned char bytes[16];
        bool time_ordered = lengths[0] == 1 && starts[0][0] == '7';
        if (destrier_random_bytes(bytes, sizeof bytes) != 0) {
            security_field_c(&out, "error");
            security_field_c(&out, "no random bytes");
        } else {
            if (time_ordered) {
                struct timespec now;
                clock_gettime(CLOCK_REALTIME, &now);
                uint64_t milliseconds =
                    (uint64_t)now.tv_sec * 1000 + (uint64_t)now.tv_nsec / 1000000;
                for (int index = 0; index < 6; index++) {
                    bytes[index] = (unsigned char)(milliseconds >> (40 - 8 * index));
                }
            }
            bytes[6] = (unsigned char)((bytes[6] & 0x0F) | (time_ordered ? 0x70 : 0x40));
            bytes[8] = (unsigned char)((bytes[8] & 0x3F) | 0x80);
            SecurityText hex = {0};
            security_hex(&hex, bytes, 16);
            char text[37];
            for (int from = 0, to = 0; from < 32; from++) {
                if (from == 8 || from == 12 || from == 16 || from == 20) {
                    text[to++] = '-';
                }
                text[to++] = hex.bytes[from];
                text[to] = '\0';
            }
            free(hex.bytes);
            security_field_c(&out, "ok");
            security_field_c(&out, text);
        }
    } else if (strcmp(name, "sha256_hex") == 0) {
        // The SHA-256 of the whole argument text's bytes (not a field, so
        // that bytes that are not UTF-8 count as they are), in lowercase hex.
        unsigned char digest[32];
        destrier_sha256((const unsigned char *)arguments->bytes, (size_t)arguments->length,
                      digest);
        SecurityText text = {0};
        security_hex(&text, digest, sizeof digest);
        security_field_c(&out, "ok");
        security_field(&out, text.bytes, text.length);
        free(text.bytes);
    } else if (strcmp(name, "sha256_base64url") == 0) {
        // The SHA-256 of the first field, in base64url without padding: a
        // PKCE code challenge (RFC 7636, S256).
        unsigned char digest[32];
        destrier_sha256((const unsigned char *)starts[0], lengths[0], digest);
        SecurityText text = {0};
        security_base64(&text, digest, sizeof digest, true);
        security_field_c(&out, "ok");
        security_field(&out, text.bytes, text.length);
        free(text.bytes);
    } else if (strcmp(name, "aws4_signature") == 0) {
        // Signature version 4 (S3 and AWS): the signing key made from the
        // secret, the date (YYYYMMDD), the region and the service, then the
        // HMAC of the string to sign with it, in hex.
        SecurityText key = {0};
        security_add(&key, "AWS4", 4);
        security_add(&key, starts[0], lengths[0]);
        unsigned char step[32];
        destrier_hmac_sha256((const unsigned char *)key.bytes, key.length,
                           (const unsigned char *)starts[1], lengths[1], step);
        free(key.bytes);
        for (int part = 2; part <= 4; part++) {
            unsigned char next[32];
            const char *input = part == 4 ? "aws4_request" : starts[part];
            size_t length = part == 4 ? 12 : lengths[part];
            destrier_hmac_sha256(step, 32, (const unsigned char *)input, length, next);
            memcpy(step, next, 32);
        }
        unsigned char signature[32];
        destrier_hmac_sha256(step, 32, (const unsigned char *)starts[4], lengths[4], signature);
        SecurityText text = {0};
        security_hex(&text, signature, sizeof signature);
        security_field_c(&out, "ok");
        security_field(&out, text.bytes, text.length);
        free(text.bytes);
    } else if (strcmp(name, "key_sign") == 0) {
        // The signature of the second field with the private key in the
        // first, RS256 or ES256 by the key, in base64url: JSON Web Tokens
        // for Apple's and Google's push services.
        unsigned char signature[1024];
        const char *problem = "the key cannot sign";
        long size = destrier_key_sign(starts[0], lengths[0], (const unsigned char *)starts[1],
                                      lengths[1], signature, sizeof signature, &problem);
        if (size < 0) {
            security_field_c(&out, "error");
            security_field_c(&out, problem);
        } else {
            SecurityText text = {0};
            security_base64(&text, signature, (size_t)size, true);
            security_field_c(&out, "ok");
            security_field(&out, text.bytes, text.length);
            free(text.bytes);
        }
    } else if (strcmp(name, "web_push_keys") == 0) {
        // A new pair of keys, public then private, in base64url.
        unsigned char public_key[65], private_key[32];
        if (destrier_web_push_keys(public_key, private_key) != 0) {
            security_field_c(&out, "error");
            security_field_c(&out, "no random bytes");
        } else {
            security_field_c(&out, "ok");
            security_field_base64(&out, public_key, sizeof public_key);
            security_field_base64(&out, private_key, sizeof private_key);
        }
    } else if (strcmp(name, "web_push_sign") == 0) {
        // The second field signed (ES256) with the private key in the first.
        size_t size = 0;
        unsigned char *key = security_unbase64(starts[0], lengths[0], &size);
        unsigned char signature[64];
        if (key == NULL || size != 32 ||
            destrier_web_push_sign(key, (const unsigned char *)starts[1], lengths[1], signature) !=
                0) {
            security_field_c(&out, "error");
            security_field_c(&out, "not a private key of `web_keys`");
        } else {
            security_field_c(&out, "ok");
            security_field_base64(&out, signature, sizeof signature);
        }
        free(key);
    } else if (strcmp(name, "key_verify") == 0) {
        // Whether the third field signs the second for the public key in
        // the first ("yes" or "no"): the updates of apps.
        size_t key_size = 0, signature_size = 0;
        unsigned char *key = security_unbase64(starts[0], lengths[0], &key_size);
        unsigned char *signature = security_unbase64(starts[2], lengths[2], &signature_size);
        bool fits = key != NULL && signature != NULL && key_size == 65 && signature_size == 64 &&
                    destrier_key_verify(key, (const unsigned char *)starts[1], lengths[1],
                                        signature);
        security_field_c(&out, "ok");
        security_field_c(&out, fits ? "yes" : "no");
        free(key);
        free(signature);
    } else if (strcmp(name, "web_push_seal") == 0) {
        // The third field sealed for the browser whose public key and
        // secret are the first two.
        size_t browser_size = 0, secret_size = 0;
        unsigned char *browser = security_unbase64(starts[0], lengths[0], &browser_size);
        unsigned char *secret = security_unbase64(starts[1], lengths[1], &secret_size);
        unsigned char *sealed = malloc(lengths[2] + 103);
        if (browser == NULL || secret == NULL || sealed == NULL || browser_size != 65 ||
            secret_size != 16 ||
            destrier_web_push_seal(browser, secret, (const unsigned char *)starts[2], lengths[2],
                                   sealed) != 0) {
            security_field_c(&out, "error");
            security_field_c(&out, "not a browser's keys");
        } else {
            security_field_c(&out, "ok");
            security_field_base64(&out, sealed, lengths[2] + 103);
        }
        free(browser);
        free(secret);
        free(sealed);
    } else if (strcmp(name, "keep") == 0) {
        // Keeps the second field under the name in the first for the
        // number of seconds in the third.
        security_keep(starts[0], lengths[0], starts[1], lengths[1], strtol(starts[2], NULL, 10));
        security_field_c(&out, "ok");
    } else if (strcmp(name, "kept") == 0) {
        if (!security_kept_text(starts[0], lengths[0], &out)) {
            security_field_c(&out, "error");
            security_field_c(&out, "nothing kept");
        }
    } else if (strcmp(name, "uri_encode") == 0) {
        // Every byte but letters, digits and `-._~` as %XX (uppercase), as
        // signature version 4 asks; `/` kept when the second field is "1".
        bool keep_slash = lengths[1] == 1 && starts[1][0] == '1';
        SecurityText text = {0};
        static const char digits[] = "0123456789ABCDEF";
        for (size_t index = 0; index < lengths[0]; index++) {
            unsigned char byte = (unsigned char)starts[0][index];
            if ((byte >= 'A' && byte <= 'Z') || (byte >= 'a' && byte <= 'z') ||
                (byte >= '0' && byte <= '9') || byte == '-' || byte == '.' || byte == '_' ||
                byte == '~' || (byte == '/' && keep_slash)) {
                security_add(&text, (const char *)&byte, 1);
            } else {
                char escaped[3] = {'%', digits[byte >> 4], digits[byte & 15]};
                security_add(&text, escaped, 3);
            }
        }
        security_field_c(&out, "ok");
        security_field(&out, text.bytes == NULL ? "" : text.bytes, text.length);
        free(text.bytes);
    } else {
        security_field_c(&out, "error");
        security_field_c(&out, "unknown operation");
    }
    String *result = destrier_string_new(out.bytes == NULL ? "" : out.bytes, (int64_t)out.length);
    free(out.bytes);
    return result;
}
