// TLS and the hashes Postgres sign-in and websockets need, over the bundled
// Mbed TLS.
//
// Compiled with Mbed TLS when `dst` is built (see build.rs), so that the
// runtime's SQL and server parts (sql.c, server.c), compiled with each
// program, need none of Mbed TLS's headers: they use only the functions
// below.

#include <errno.h>
#include <pthread.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

#include "mbedtls/base64.h"
#include "mbedtls/ctr_drbg.h"
#include "mbedtls/entropy.h"
#include "mbedtls/error.h"
#include "mbedtls/gcm.h"
#include "mbedtls/md.h"
#include "mbedtls/md5.h"
#include "mbedtls/net_sockets.h"
#include "mbedtls/pk.h"
#include "mbedtls/pkcs5.h"
#include "mbedtls/rsa.h"
#include "mbedtls/sha1.h"
#include "mbedtls/sha256.h"
#include "mbedtls/ssl.h"
#include "mbedtls/x509_crt.h"
#include "psa/crypto.h"

// ----- Random bytes ---------------------------------------------------------------

static pthread_once_t random_once = PTHREAD_ONCE_INIT;
static pthread_mutex_t random_lock = PTHREAD_MUTEX_INITIALIZER;
static mbedtls_entropy_context entropy;
static mbedtls_ctr_drbg_context drbg;
static int random_ready = -1;

static void random_start(void) {
    psa_crypto_init();
    mbedtls_entropy_init(&entropy);
    mbedtls_ctr_drbg_init(&drbg);
    const unsigned char personal[] = "destrier postgres";
    random_ready = mbedtls_ctr_drbg_seed(&drbg, mbedtls_entropy_func, &entropy, personal,
                                         sizeof personal - 1);
}

// The generator is shared by every connection, so each use takes the lock.
static int random_bytes(void *argument, unsigned char *out, size_t length) {
    (void)argument;
    pthread_mutex_lock(&random_lock);
    int result = mbedtls_ctr_drbg_random(&drbg, out, length);
    pthread_mutex_unlock(&random_lock);
    return result;
}

int destrier_random_bytes(unsigned char *out, size_t length) {
    pthread_once(&random_once, random_start);
    if (random_ready != 0) {
        return -1;
    }
    return random_bytes(NULL, out, length);
}

// ----- Hashes -----------------------------------------------------------------------

void destrier_sha256(const unsigned char *input, size_t length, unsigned char out[32]) {
    mbedtls_sha256(input, length, out, 0);
}

void destrier_hmac_sha256(const unsigned char *key, size_t key_length,
                        const unsigned char *input, size_t length, unsigned char out[32]) {
    mbedtls_md_hmac(mbedtls_md_info_from_type(MBEDTLS_MD_SHA256), key, key_length, input,
                    length, out);
}

int destrier_pbkdf2_sha256(const unsigned char *password, size_t password_length,
                         const unsigned char *salt, size_t salt_length, unsigned iterations,
                         unsigned char out[32]) {
    return mbedtls_pkcs5_pbkdf2_hmac_ext(MBEDTLS_MD_SHA256, password, password_length, salt,
                                         salt_length, iterations, 32, out);
}

void destrier_md5(const unsigned char *input, size_t length, unsigned char out[16]) {
    mbedtls_md5(input, length, out);
}

void destrier_sha1(const unsigned char *input, size_t length, unsigned char out[20]) {
    mbedtls_sha1(input, length, out);
}

// Encrypts `input` with the RSA public key in `pem` (PEM text, NUL-ended),
// with OAEP padding and SHA-1, as MySQL's caching_sha2_password asks when
// the password is sent with no TLS. Gives the length written into `out`
// (room for `room` bytes), or -1.
long destrier_rsa_oaep_encrypt(const char *pem, const unsigned char *input, size_t length,
                               unsigned char *out, size_t room) {
    pthread_once(&random_once, random_start);
    if (random_ready != 0) {
        return -1;
    }
    mbedtls_pk_context key;
    mbedtls_pk_init(&key);
    long written = -1;
    if (mbedtls_pk_parse_public_key(&key, (const unsigned char *)pem, strlen(pem) + 1) == 0 &&
        mbedtls_pk_get_type(&key) == MBEDTLS_PK_RSA) {
        mbedtls_rsa_context *rsa = mbedtls_pk_rsa(key);
        size_t size = mbedtls_rsa_get_len(rsa);
        if (size <= room && mbedtls_rsa_set_padding(rsa, MBEDTLS_RSA_PKCS_V21, MBEDTLS_MD_SHA1) == 0 &&
            mbedtls_rsa_rsaes_oaep_encrypt(rsa, random_bytes, NULL, NULL, 0, length, input, out) ==
                0) {
            written = (long)size;
        }
    }
    mbedtls_pk_free(&key);
    return written;
}

// The `md` digest named `name` (md5, sha1, sha256, sha512, sha3-256...), or
// NULL.
static const mbedtls_md_info_t *digest_named(const char *name) {
    static const struct {
        const char *name;
        mbedtls_md_type_t type;
    } digests[] = {
        {"md5", MBEDTLS_MD_MD5},           {"sha1", MBEDTLS_MD_SHA1},
        {"sha224", MBEDTLS_MD_SHA224},     {"sha256", MBEDTLS_MD_SHA256},
        {"sha384", MBEDTLS_MD_SHA384},     {"sha512", MBEDTLS_MD_SHA512},
        {"sha3-256", MBEDTLS_MD_SHA3_256}, {"sha3-512", MBEDTLS_MD_SHA3_512},
    };
    for (size_t index = 0; index < sizeof digests / sizeof digests[0]; index++) {
        if (strcmp(digests[index].name, name) == 0) {
            return mbedtls_md_info_from_type(digests[index].type);
        }
    }
    return NULL;
}

// The digest named `name` of `input` into `out` (64 bytes of room): its
// size in bytes, or 0 for an unknown name. With a key, the HMAC.
size_t destrier_digest(const char *name, const unsigned char *key, size_t key_length,
                       bool keyed, const unsigned char *input, size_t length,
                       unsigned char out[64]) {
    const mbedtls_md_info_t *info = digest_named(name);
    if (info == NULL) {
        return 0;
    }
    int failed = keyed ? mbedtls_md_hmac(info, key, key_length, input, length, out)
                       : mbedtls_md(info, input, length, out);
    return failed != 0 ? 0 : mbedtls_md_get_size(info);
}

// Base64 of `length` bytes into `out`, which has room for 4 * ((length + 2)
// / 3) + 1 bytes, ending with a NUL.
void destrier_base64(const unsigned char *input, size_t length, char *out, size_t room) {
    size_t written = 0;
    if (mbedtls_base64_encode((unsigned char *)out, room, &written, input, length) != 0) {
        written = 0;
    }
    out[written] = '\0';
}

// AES-256-GCM, for sealed tokens: `out` gets the ciphertext then the
// 16-byte tag (`length` + 16 bytes). 0 when done.
int destrier_aes_gcm_seal(const unsigned char key[32], const unsigned char nonce[12],
                        const unsigned char *input, size_t length, unsigned char *out) {
    mbedtls_gcm_context gcm;
    mbedtls_gcm_init(&gcm);
    int result = mbedtls_gcm_setkey(&gcm, MBEDTLS_CIPHER_ID_AES, key, 256);
    if (result == 0) {
        result = mbedtls_gcm_crypt_and_tag(&gcm, MBEDTLS_GCM_ENCRYPT, length, nonce, 12, NULL, 0,
                                           input, out, 16, out + length);
    }
    mbedtls_gcm_free(&gcm);
    return result;
}

// Opens what `destrier_aes_gcm_seal` sealed (`length` + 16 bytes) into `out`
// (`length` bytes). 0 when the tag is right.
int destrier_aes_gcm_open(const unsigned char key[32], const unsigned char nonce[12],
                        const unsigned char *input, size_t length, unsigned char *out) {
    mbedtls_gcm_context gcm;
    mbedtls_gcm_init(&gcm);
    int result = mbedtls_gcm_setkey(&gcm, MBEDTLS_CIPHER_ID_AES, key, 256);
    if (result == 0) {
        result = mbedtls_gcm_auth_decrypt(&gcm, length, nonce, 12, NULL, 0, input + length, 16,
                                          input, out);
    }
    mbedtls_gcm_free(&gcm);
    return result;
}

// ----- TLS ----------------------------------------------------------------------------

typedef struct DestrierTls {
    int socket;
    mbedtls_ssl_context ssl;
    mbedtls_ssl_config config;
    mbedtls_x509_crt roots;
} DestrierTls;

static int tls_send(void *argument, const unsigned char *bytes, size_t length) {
    DestrierTls *tls = argument;
    for (;;) {
        ssize_t sent = send(tls->socket, bytes, length, MSG_NOSIGNAL);
        if (sent >= 0) {
            return (int)sent;
        }
        if (errno != EINTR) {
            return MBEDTLS_ERR_NET_SEND_FAILED;
        }
    }
}

static int tls_receive(void *argument, unsigned char *bytes, size_t length) {
    DestrierTls *tls = argument;
    for (;;) {
        ssize_t received = recv(tls->socket, bytes, length, 0);
        if (received >= 0) {
            return (int)received;
        }
        if (errno != EINTR) {
            return MBEDTLS_ERR_NET_RECV_FAILED;
        }
    }
}

static char *tls_failure(const char *doing, int code) {
    char reason[256];
    mbedtls_strerror(code, reason, sizeof reason);
    size_t length = strlen(doing) + strlen(reason) + 3;
    char *message = malloc(length);
    if (message != NULL) {
        snprintf(message, length, "%s: %s", doing, reason);
    }
    return message;
}

// The system's trusted certificates, from the first bundle found.
static const char *const root_files[] = {
    "/etc/ssl/certs/ca-certificates.crt",                // Debian, Ubuntu, Arch, Alpine
    "/etc/pki/tls/certs/ca-bundle.crt",                  // Fedora, RHEL
    "/etc/ssl/ca-bundle.pem",                            // openSUSE
    "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem", // RHEL, CentOS
    "/etc/ssl/cert.pem",                                 // macOS, Alpine, BSDs
    "/usr/local/etc/openssl/cert.pem",                   // Homebrew
    NULL,
};

void destrier_tls_end(DestrierTls *tls) {
    if (tls == NULL) {
        return;
    }
    mbedtls_ssl_close_notify(&tls->ssl);
    mbedtls_ssl_free(&tls->ssl);
    mbedtls_ssl_config_free(&tls->config);
    mbedtls_x509_crt_free(&tls->roots);
    free(tls);
}

// Starts TLS on a connected socket. `verify`: 0 checks no certificate, 1
// checks that a trusted authority signed the server's, 2 also that it names
// `host`. `root_file`, when not NULL, holds the trusted certificates instead
// of the system's. On failure, returns NULL and sets `*error`.
DestrierTls *destrier_tls_start(int socket, const char *host, int verify, const char *root_file,
                            char **error) {
    pthread_once(&random_once, random_start);
    if (random_ready != 0) {
        *error = tls_failure("cannot seed the random generator for TLS", random_ready);
        return NULL;
    }
    DestrierTls *tls = calloc(1, sizeof(DestrierTls));
    if (tls == NULL) {
        *error = NULL;
        return NULL;
    }
    tls->socket = socket;
    mbedtls_ssl_init(&tls->ssl);
    mbedtls_ssl_config_init(&tls->config);
    mbedtls_x509_crt_init(&tls->roots);
    int result = mbedtls_ssl_config_defaults(&tls->config, MBEDTLS_SSL_IS_CLIENT,
                                             MBEDTLS_SSL_TRANSPORT_STREAM,
                                             MBEDTLS_SSL_PRESET_DEFAULT);
    if (result != 0) {
        *error = tls_failure("cannot set up TLS", result);
        destrier_tls_end(tls);
        return NULL;
    }
    mbedtls_ssl_conf_rng(&tls->config, random_bytes, NULL);
    if (verify > 0) {
        int loaded = -1;
        if (root_file != NULL) {
            loaded = mbedtls_x509_crt_parse_file(&tls->roots, root_file);
            if (loaded < 0) {
                char doing[512];
                snprintf(doing, sizeof doing, "cannot read the certificates in %s", root_file);
                *error = tls_failure(doing, loaded);
                destrier_tls_end(tls);
                return NULL;
            }
        } else {
            for (int index = 0; root_files[index] != NULL && loaded < 0; index++) {
                if (access(root_files[index], R_OK) == 0) {
                    loaded = mbedtls_x509_crt_parse_file(&tls->roots, root_files[index]);
                }
            }
            if (loaded < 0) {
                *error = strdup("cannot find the system's trusted certificates to check the "
                                "server's; give a file with sslrootcert=path");
                destrier_tls_end(tls);
                return NULL;
            }
        }
        mbedtls_ssl_conf_ca_chain(&tls->config, &tls->roots, NULL);
        mbedtls_ssl_conf_authmode(&tls->config, MBEDTLS_SSL_VERIFY_REQUIRED);
    } else {
        mbedtls_ssl_conf_authmode(&tls->config, MBEDTLS_SSL_VERIFY_NONE);
    }
    result = mbedtls_ssl_setup(&tls->ssl, &tls->config);
    if (result == 0) {
        // Without a name to check, the name check is skipped on purpose.
        result = mbedtls_ssl_set_hostname(&tls->ssl, verify == 2 ? host : NULL);
    }
    if (result != 0) {
        *error = tls_failure("cannot set up TLS", result);
        destrier_tls_end(tls);
        return NULL;
    }
    mbedtls_ssl_set_bio(&tls->ssl, tls, tls_send, tls_receive, NULL);
    while ((result = mbedtls_ssl_handshake(&tls->ssl)) != 0) {
        if (result != MBEDTLS_ERR_SSL_WANT_READ && result != MBEDTLS_ERR_SSL_WANT_WRITE) {
            uint32_t flags = mbedtls_ssl_get_verify_result(&tls->ssl);
            if (verify > 0 && flags != 0 && flags != (uint32_t)-1) {
                char details[512];
                mbedtls_x509_crt_verify_info(details, sizeof details, "", flags);
                size_t length = strlen(details);
                while (length > 0 && details[length - 1] == '\n') {
                    details[--length] = '\0';
                }
                for (size_t index = 0; index < length; index++) {
                    if (details[index] == '\n') {
                        details[index] = ';';
                    }
                }
                size_t size = length + 64;
                *error = malloc(size);
                if (*error != NULL) {
                    snprintf(*error, size, "the server's certificate is not trusted: %s",
                             details);
                }
            } else {
                *error = tls_failure("the TLS handshake failed", result);
            }
            destrier_tls_end(tls);
            return NULL;
        }
    }
    return tls;
}

// Sends every byte; returns 0, or -1 when the connection failed.
int destrier_tls_send(DestrierTls *tls, const unsigned char *bytes, size_t length) {
    while (length > 0) {
        int sent = mbedtls_ssl_write(&tls->ssl, bytes, length);
        if (sent == MBEDTLS_ERR_SSL_WANT_READ || sent == MBEDTLS_ERR_SSL_WANT_WRITE) {
            continue;
        }
        if (sent < 0) {
            return -1;
        }
        bytes += sent;
        length -= (size_t)sent;
    }
    return 0;
}

// Receives some bytes: how many, 0 when the server closed the connection, or
// -1 when it failed.
long destrier_tls_receive(DestrierTls *tls, unsigned char *bytes, size_t length) {
    for (;;) {
        int received = mbedtls_ssl_read(&tls->ssl, bytes, length);
        if (received == MBEDTLS_ERR_SSL_WANT_READ || received == MBEDTLS_ERR_SSL_WANT_WRITE ||
            received == MBEDTLS_ERR_SSL_RECEIVED_NEW_SESSION_TICKET) {
            continue;
        }
        if (received == MBEDTLS_ERR_SSL_PEER_CLOSE_NOTIFY) {
            return 0;
        }
        return received < 0 ? -1 : received;
    }
}

// Bytes already received and decrypted, waiting to be read.
long destrier_tls_pending(DestrierTls *tls) {
    return (long)mbedtls_ssl_get_bytes_avail(&tls->ssl);
}

// ----- TLS for servers ------------------------------------------------------------

// What every connection of a server shares: its certificate chain and key.
typedef struct DestrierTlsServer {
    mbedtls_ssl_config config;
    mbedtls_x509_crt chain;
    mbedtls_pk_context key;
} DestrierTlsServer;

void destrier_tls_server_end(DestrierTlsServer *server) {
    if (server == NULL) {
        return;
    }
    mbedtls_ssl_config_free(&server->config);
    mbedtls_x509_crt_free(&server->chain);
    mbedtls_pk_free(&server->key);
    free(server);
}

// Reads a server's certificate chain and private key (PEM files). On
// failure, returns NULL and sets `*error`.
DestrierTlsServer *destrier_tls_server_new(const char *certificate, const char *key, char **error) {
    pthread_once(&random_once, random_start);
    if (random_ready != 0) {
        *error = tls_failure("cannot seed the random generator for TLS", random_ready);
        return NULL;
    }
    DestrierTlsServer *server = calloc(1, sizeof(DestrierTlsServer));
    if (server == NULL) {
        *error = NULL;
        return NULL;
    }
    mbedtls_ssl_config_init(&server->config);
    mbedtls_x509_crt_init(&server->chain);
    mbedtls_pk_init(&server->key);
    char doing[600];
    int result = mbedtls_x509_crt_parse_file(&server->chain, certificate);
    if (result != 0) {
        snprintf(doing, sizeof doing, "cannot read the certificate %s", certificate);
        *error = tls_failure(doing, result);
        destrier_tls_server_end(server);
        return NULL;
    }
    result = mbedtls_pk_parse_keyfile(&server->key, key, NULL, random_bytes, NULL);
    if (result != 0) {
        snprintf(doing, sizeof doing, "cannot read the private key %s", key);
        *error = tls_failure(doing, result);
        destrier_tls_server_end(server);
        return NULL;
    }
    result = mbedtls_ssl_config_defaults(&server->config, MBEDTLS_SSL_IS_SERVER,
                                         MBEDTLS_SSL_TRANSPORT_STREAM,
                                         MBEDTLS_SSL_PRESET_DEFAULT);
    if (result == 0) {
        mbedtls_ssl_conf_rng(&server->config, random_bytes, NULL);
        result = mbedtls_ssl_conf_own_cert(&server->config, &server->chain, &server->key);
    }
    if (result != 0) {
        snprintf(doing, sizeof doing, "cannot use the certificate %s with the key %s",
                 certificate, key);
        *error = tls_failure(doing, result);
        destrier_tls_server_end(server);
        return NULL;
    }
    return server;
}

// Starts TLS on an accepted connection; NULL when the handshake failed.
DestrierTls *destrier_tls_accept(DestrierTlsServer *server, int socket) {
    DestrierTls *tls = calloc(1, sizeof(DestrierTls));
    if (tls == NULL) {
        return NULL;
    }
    tls->socket = socket;
    mbedtls_ssl_init(&tls->ssl);
    mbedtls_ssl_config_init(&tls->config);  // unused: the server's is shared
    mbedtls_x509_crt_init(&tls->roots);
    if (mbedtls_ssl_setup(&tls->ssl, &server->config) != 0) {
        destrier_tls_end(tls);
        return NULL;
    }
    mbedtls_ssl_set_bio(&tls->ssl, tls, tls_send, tls_receive, NULL);
    int result;
    while ((result = mbedtls_ssl_handshake(&tls->ssl)) != 0) {
        if (result != MBEDTLS_ERR_SSL_WANT_READ && result != MBEDTLS_ERR_SSL_WANT_WRITE) {
            mbedtls_ssl_free(&tls->ssl);
            mbedtls_ssl_config_free(&tls->config);
            mbedtls_x509_crt_free(&tls->roots);
            free(tls);
            return NULL;
        }
    }
    return tls;
}
