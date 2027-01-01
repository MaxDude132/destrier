// TLS and the hashes Postgres sign-in and websockets need, over the bundled
// Mbed TLS.
//
// Compiled with Mbed TLS when `dst` is built (see build.rs), so that the
// runtime's SQL and server parts (sql.c, server.c), compiled with each
// program, need none of Mbed TLS's headers: they use only the functions
// below.

#include <errno.h>
#ifdef DESTRIER_WINDOWS
// Winsock, with the POSIX names the calls below use.
#include "win32.h"
#endif
#include <pthread.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#ifndef DESTRIER_WINDOWS
#include <sys/socket.h>
#endif
#include <unistd.h>

#include "mbedtls/asn1.h"
#include "mbedtls/base64.h"
#include "mbedtls/ctr_drbg.h"
#include "mbedtls/ecdsa.h"
#include "mbedtls/ecp.h"
#include "mbedtls/entropy.h"
#include "mbedtls/error.h"
#include "mbedtls/gcm.h"
#include "mbedtls/md.h"
#include "mbedtls/md5.h"
#include "mbedtls/net_sockets.h"
#include "mbedtls/pk.h"
#include "mbedtls/pkcs5.h"
#include "mbedtls/platform_util.h"
#include "mbedtls/sha1.h"
#include "mbedtls/sha256.h"
#include "mbedtls/ssl.h"
#include "mbedtls/x509_crt.h"
#include "psa/crypto.h"

// TLS 1.3 keeps its keys in one table for the whole process: without its
// locks, connections opened at the same time on several threads now and then
// fail.
#if !defined(MBEDTLS_THREADING_C) || !defined(MBEDTLS_THREADING_PTHREAD)
#error "Mbed TLS must be built with its locks (mbedtls_config.h)"
#endif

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

// SHA-256 with the x86 SHA instructions (most x86-64 processors since
// 2017-2019), about 4 times as fast as Mbed TLS's portable code. Checked
// once, when first used; other processors keep Mbed TLS.
#if defined(__x86_64__) && (defined(__GNUC__) || defined(__clang__))
#include <cpuid.h>
#include <immintrin.h>

#define SHA_NI_AVAILABLE 1

static const uint32_t sha_ni_rounds[64] = {
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
    0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
    0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
    0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
    0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
    0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
    0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
    0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
    0xc67178f2,
};

// 0 not checked yet, 1 the processor has the instructions, -1 it does not.
static _Atomic int sha_ni_state;

static bool sha_ni_available(void) {
    int state = sha_ni_state;
    if (state == 0) {
        unsigned a, b, c, d;
        bool sse = __get_cpuid(1, &a, &b, &c, &d) && (c & (1u << 9)) && (c & (1u << 19));
        bool sha = __get_cpuid_count(7, 0, &a, &b, &c, &d) && (b & (1u << 29));
        state = sse && sha ? 1 : -1;
        sha_ni_state = state;
    }
    return state == 1;
}

// Runs `blocks` 64-byte blocks of `data` through `state` (A..H).
__attribute__((target("sha,ssse3,sse4.1"))) static void
sha_ni_blocks(uint32_t state[8], const unsigned char *data, size_t blocks) {
    const __m128i order = _mm_set_epi64x(0x0c0d0e0f08090a0bULL, 0x0405060700010203ULL);
    __m128i swapped = _mm_shuffle_epi32(_mm_loadu_si128((const __m128i *)&state[0]), 0xB1);
    __m128i state1 = _mm_shuffle_epi32(_mm_loadu_si128((const __m128i *)&state[4]), 0x1B);
    __m128i state0 = _mm_alignr_epi8(swapped, state1, 8);  // ABEF
    state1 = _mm_blend_epi16(state1, swapped, 0xF0);       // CDGH
    while (blocks-- > 0) {
        __m128i saved0 = state0;
        __m128i saved1 = state1;
        __m128i words[4];
        for (int group = 0; group < 16; group++) {
            __m128i message;
            if (group < 4) {
                message = _mm_shuffle_epi8(
                    _mm_loadu_si128((const __m128i *)(data + group * 16)), order);
            } else {
                // W[t..t+3] from W[t-16..t-1], the four groups before.
                __m128i first = _mm_sha256msg1_epu32(words[group & 3], words[(group + 1) & 3]);
                __m128i middle =
                    _mm_alignr_epi8(words[(group + 3) & 3], words[(group + 2) & 3], 4);
                message = _mm_sha256msg2_epu32(_mm_add_epi32(first, middle),
                                               words[(group + 3) & 3]);
            }
            words[group & 3] = message;
            __m128i added = _mm_add_epi32(
                message, _mm_loadu_si128((const __m128i *)&sha_ni_rounds[group * 4]));
            state1 = _mm_sha256rnds2_epu32(state1, state0, added);
            state0 = _mm_sha256rnds2_epu32(state0, state1, _mm_shuffle_epi32(added, 0x0E));
        }
        state0 = _mm_add_epi32(state0, saved0);
        state1 = _mm_add_epi32(state1, saved1);
        data += 64;
    }
    swapped = _mm_shuffle_epi32(state0, 0x1B);  // FEBA
    state1 = _mm_shuffle_epi32(state1, 0xB1);   // DCHG
    state0 = _mm_blend_epi16(swapped, state1, 0xF0);  // DCBA
    state1 = _mm_alignr_epi8(state1, swapped, 8);     // HGFE
    _mm_storeu_si128((__m128i *)&state[0], state0);
    _mm_storeu_si128((__m128i *)&state[4], state1);
}

static void sha_ni_sha256(const unsigned char *input, size_t length, unsigned char out[32]) {
    uint32_t state[8] = {0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                         0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19};
    size_t whole = length / 64;
    sha_ni_blocks(state, input, whole);
    // The rest, the 0x80 byte, zeros, then the length in bits.
    unsigned char last[128] = {0};
    size_t rest = length - whole * 64;
    memcpy(last, input + whole * 64, rest);
    last[rest] = 0x80;
    size_t size = rest + 9 <= 64 ? 64 : 128;
    uint64_t bits = (uint64_t)length * 8;
    for (int index = 0; index < 8; index++) {
        last[size - 1 - index] = (unsigned char)(bits >> (index * 8));
    }
    sha_ni_blocks(state, last, size / 64);
    for (int index = 0; index < 8; index++) {
        out[index * 4] = (unsigned char)(state[index] >> 24);
        out[index * 4 + 1] = (unsigned char)(state[index] >> 16);
        out[index * 4 + 2] = (unsigned char)(state[index] >> 8);
        out[index * 4 + 3] = (unsigned char)state[index];
    }
}
#endif

void destrier_sha256(const unsigned char *input, size_t length, unsigned char out[32]) {
#ifdef SHA_NI_AVAILABLE
    if (sha_ni_available()) {
        sha_ni_sha256(input, length, out);
        return;
    }
#endif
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

// The signature of `length` bytes of `input` with the private key `pem`
// (PEM, PKCS#8 or the key's own form) and SHA-256, as JSON Web Tokens make
// them: RS256 (RSA PKCS#1 v1.5) for an RSA key, ES256 (ECDSA, r and s each
// as many bytes as the curve, one after the other) for an EC key. Gives the
// length written into `out` (room for `room` bytes), or -1 with the reason
// in `problem`.
long destrier_key_sign(const char *pem, size_t pem_length, const unsigned char *input,
                       size_t length, unsigned char *out, size_t room, const char **problem) {
    pthread_once(&random_once, random_start);
    if (random_ready != 0) {
        *problem = "no random bytes";
        return -1;
    }
    unsigned char digest[32];
    destrier_sha256(input, length, digest);
    // mbedtls asks for the PEM text with its ending NUL.
    char *text = malloc(pem_length + 1);
    if (text == NULL) {
        *problem = "out of memory";
        return -1;
    }
    memcpy(text, pem, pem_length);
    text[pem_length] = '\0';
    mbedtls_pk_context key;
    mbedtls_pk_init(&key);
    long written = -1;
    unsigned char signature[MBEDTLS_PK_SIGNATURE_MAX_SIZE];
    size_t size = 0;
    if (mbedtls_pk_parse_key(&key, (const unsigned char *)text, pem_length + 1, NULL, 0,
                             random_bytes, NULL) != 0) {
        *problem = "not a private key in PEM";
    } else if (mbedtls_pk_sign(&key, MBEDTLS_MD_SHA256, digest, sizeof digest, signature,
                               sizeof signature, &size, random_bytes, NULL) != 0) {
        *problem = "the key cannot sign";
    } else if (mbedtls_pk_get_type(&key) == MBEDTLS_PK_RSA) {
        if (size <= room) {
            memcpy(out, signature, size);
            written = (long)size;
        } else {
            *problem = "the key is too long";
        }
    } else if (mbedtls_pk_can_do(&key, MBEDTLS_PK_ECDSA)) {
        // ECDSA signs as DER: SEQUENCE { INTEGER r, INTEGER s }.
        size_t half = (mbedtls_pk_get_bitlen(&key) + 7) / 8;
        unsigned char *at = signature;
        const unsigned char *end = signature + size;
        size_t sequence = 0;
        mbedtls_mpi r, s;
        mbedtls_mpi_init(&r);
        mbedtls_mpi_init(&s);
        if (2 * half <= room &&
            mbedtls_asn1_get_tag(&at, end, &sequence,
                                 MBEDTLS_ASN1_CONSTRUCTED | MBEDTLS_ASN1_SEQUENCE) == 0 &&
            mbedtls_asn1_get_mpi(&at, end, &r) == 0 && mbedtls_asn1_get_mpi(&at, end, &s) == 0 &&
            mbedtls_mpi_write_binary(&r, out, half) == 0 &&
            mbedtls_mpi_write_binary(&s, out + half, half) == 0) {
            written = (long)(2 * half);
        } else {
            *problem = "the key cannot sign";
        }
        mbedtls_mpi_free(&r);
        mbedtls_mpi_free(&s);
    } else {
        *problem = "only RSA and EC keys sign";
    }
    mbedtls_pk_free(&key);
    mbedtls_platform_zeroize(text, pem_length);
    free(text);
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
    if (!keyed && strcmp(name, "sha256") == 0) {
        destrier_sha256(input, length, out);
        return 32;
    }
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

// ----- Web push (RFC 8291 and 8292) ---------------------------------------------------

// Makes a pair of keys on the curve P-256: the public one as browsers take
// it (0x04, x, y) and the private number. 0 when done.
int destrier_web_push_keys(unsigned char public_key[65], unsigned char private_key[32]) {
    unsigned char byte;
    if (destrier_random_bytes(&byte, 1) != 0) {
        return -1;
    }
    mbedtls_ecp_group group;
    mbedtls_ecp_point point;
    mbedtls_mpi number;
    mbedtls_ecp_group_init(&group);
    mbedtls_ecp_point_init(&point);
    mbedtls_mpi_init(&number);
    size_t size = 0;
    int result = mbedtls_ecp_group_load(&group, MBEDTLS_ECP_DP_SECP256R1);
    if (result == 0) {
        result = mbedtls_ecp_gen_keypair(&group, &number, &point, random_bytes, NULL);
    }
    if (result == 0) {
        result = mbedtls_mpi_write_binary(&number, private_key, 32);
    }
    if (result == 0) {
        result = mbedtls_ecp_point_write_binary(&group, &point, MBEDTLS_ECP_PF_UNCOMPRESSED, &size,
                                                public_key, 65);
    }
    mbedtls_mpi_free(&number);
    mbedtls_ecp_point_free(&point);
    mbedtls_ecp_group_free(&group);
    return result;
}

// Signs with the private number of `destrier_web_push_keys` (ES256): r and
// s, 32 bytes each. 0 when done.
int destrier_web_push_sign(const unsigned char private_key[32], const unsigned char *input,
                           size_t length, unsigned char out[64]) {
    unsigned char byte;
    if (destrier_random_bytes(&byte, 1) != 0) {
        return -1;
    }
    unsigned char digest[32];
    destrier_sha256(input, length, digest);
    mbedtls_ecp_group group;
    mbedtls_mpi number, r, s;
    mbedtls_ecp_group_init(&group);
    mbedtls_mpi_init(&number);
    mbedtls_mpi_init(&r);
    mbedtls_mpi_init(&s);
    int result = mbedtls_ecp_group_load(&group, MBEDTLS_ECP_DP_SECP256R1);
    if (result == 0) {
        result = mbedtls_mpi_read_binary(&number, private_key, 32);
    }
    if (result == 0) {
        result = mbedtls_ecp_check_privkey(&group, &number);
    }
    if (result == 0) {
        result = mbedtls_ecdsa_sign(&group, &r, &s, &number, digest, sizeof digest, random_bytes,
                                    NULL);
    }
    if (result == 0) {
        result = mbedtls_mpi_write_binary(&r, out, 32);
    }
    if (result == 0) {
        result = mbedtls_mpi_write_binary(&s, out + 32, 32);
    }
    mbedtls_mpi_free(&number);
    mbedtls_mpi_free(&r);
    mbedtls_mpi_free(&s);
    mbedtls_ecp_group_free(&group);
    return result;
}

// Whether `signature` is that of `length` bytes of `input` (ES256, r and s
// one after the other) made with the private key of `public_key`.
int destrier_key_verify(const unsigned char public_key[65], const unsigned char *input,
                        size_t length, const unsigned char signature[64]) {
    unsigned char digest[32];
    destrier_sha256(input, length, digest);
    mbedtls_ecp_group group;
    mbedtls_ecp_point point;
    mbedtls_mpi r, s;
    mbedtls_ecp_group_init(&group);
    mbedtls_ecp_point_init(&point);
    mbedtls_mpi_init(&r);
    mbedtls_mpi_init(&s);
    bool fits = mbedtls_ecp_group_load(&group, MBEDTLS_ECP_DP_SECP256R1) == 0 &&
                mbedtls_ecp_point_read_binary(&group, &point, public_key, 65) == 0 &&
                mbedtls_ecp_check_pubkey(&group, &point) == 0 &&
                mbedtls_mpi_read_binary(&r, signature, 32) == 0 &&
                mbedtls_mpi_read_binary(&s, signature + 32, 32) == 0 &&
                mbedtls_ecdsa_verify(&group, digest, sizeof digest, &point, &r, &s) == 0;
    mbedtls_mpi_free(&r);
    mbedtls_mpi_free(&s);
    mbedtls_ecp_point_free(&point);
    mbedtls_ecp_group_free(&group);
    return fits;
}

// Seals `input` for the browser with these keys: the body its push service
// takes (`aes128gcm`, one record), 103 bytes longer than `input`. `salt` and
// the pair `own_public` and `own_private` are for this message only. 0 when
// done; not 0 when the browser's key is not one.
int destrier_web_push_seal_with(const unsigned char browser[65], const unsigned char secret[16],
                                const unsigned char salt[16], const unsigned char own_public[65],
                                const unsigned char own_private[32], const unsigned char *input,
                                size_t length, unsigned char *out) {
    unsigned char shared[32];
    mbedtls_ecp_group group;
    mbedtls_ecp_point theirs, product;
    mbedtls_mpi number;
    mbedtls_ecp_group_init(&group);
    mbedtls_ecp_point_init(&theirs);
    mbedtls_ecp_point_init(&product);
    mbedtls_mpi_init(&number);
    unsigned char written[65];
    size_t size = 0;
    int result = mbedtls_ecp_group_load(&group, MBEDTLS_ECP_DP_SECP256R1);
    if (result == 0) {
        result = mbedtls_ecp_point_read_binary(&group, &theirs, browser, 65);
    }
    if (result == 0) {
        result = mbedtls_ecp_check_pubkey(&group, &theirs);
    }
    if (result == 0) {
        result = mbedtls_mpi_read_binary(&number, own_private, 32);
    }
    if (result == 0) {
        result = mbedtls_ecp_mul(&group, &product, &number, &theirs, random_bytes, NULL);
    }
    if (result == 0) {
        result = mbedtls_ecp_point_write_binary(&group, &product, MBEDTLS_ECP_PF_UNCOMPRESSED,
                                                &size, written, sizeof written);
    }
    mbedtls_mpi_free(&number);
    mbedtls_ecp_point_free(&theirs);
    mbedtls_ecp_point_free(&product);
    mbedtls_ecp_group_free(&group);
    if (result != 0) {
        return result;
    }
    memcpy(shared, written + 1, 32);
    // HKDF twice: from the shared secret and the browser's own, then from
    // the salt. (Each value wanted fits in the first block.)
    unsigned char step[32], first[32], second[32], key[32], nonce[32];
    destrier_hmac_sha256(secret, 16, shared, 32, step);
    unsigned char info[14 + 65 + 65 + 1];
    memcpy(info, "WebPush: info", 14);
    memcpy(info + 14, browser, 65);
    memcpy(info + 14 + 65, own_public, 65);
    info[sizeof info - 1] = 1;
    destrier_hmac_sha256(step, 32, info, sizeof info, first);
    destrier_hmac_sha256(salt, 16, first, 32, second);
    static const unsigned char key_info[] = "Content-Encoding: aes128gcm\0\1";
    static const unsigned char nonce_info[] = "Content-Encoding: nonce\0\1";
    destrier_hmac_sha256(second, 32, key_info, sizeof key_info - 1, key);
    destrier_hmac_sha256(second, 32, nonce_info, sizeof nonce_info - 1, nonce);
    // The salt, the record's size (4096), and the message's public key.
    memcpy(out, salt, 16);
    static const unsigned char record[5] = {0, 0, 16, 0, 65};
    memcpy(out + 16, record, 5);
    memcpy(out + 21, own_public, 65);
    unsigned char *body = out + 86;
    memcpy(body, input, length);
    body[length] = 2;  // the last record
    mbedtls_gcm_context gcm;
    mbedtls_gcm_init(&gcm);
    result = mbedtls_gcm_setkey(&gcm, MBEDTLS_CIPHER_ID_AES, key, 128);
    if (result == 0) {
        result = mbedtls_gcm_crypt_and_tag(&gcm, MBEDTLS_GCM_ENCRYPT, length + 1, nonce, 12, NULL,
                                           0, body, body, 16, body + length + 1);
    }
    mbedtls_gcm_free(&gcm);
    return result;
}

int destrier_web_push_seal(const unsigned char browser[65], const unsigned char secret[16],
                           const unsigned char *input, size_t length, unsigned char *out) {
    unsigned char salt[16], own_public[65], own_private[32];
    if (destrier_random_bytes(salt, sizeof salt) != 0 ||
        destrier_web_push_keys(own_public, own_private) != 0) {
        return -1;
    }
    int result = destrier_web_push_seal_with(browser, secret, salt, own_public, own_private, input,
                                             length, out);
    mbedtls_platform_zeroize(own_private, sizeof own_private);
    return result;
}

// ----- TLS ----------------------------------------------------------------------------

typedef struct DestrierTls {
    int socket;
    // A server's: reads take what has come and never wait.
    bool ready_only;
    mbedtls_ssl_context ssl;
    mbedtls_ssl_config config;
    mbedtls_x509_crt roots;
    // The system's certificates, held during the handshake.
    struct TrustedRoots *trusted;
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
        ssize_t received = recv(tls->socket, bytes, length, tls->ready_only ? MSG_DONTWAIT : 0);
        if (received >= 0) {
            return (int)received;
        }
        if (tls->ready_only && (errno == EAGAIN || errno == EWOULDBLOCK)) {
            return MBEDTLS_ERR_SSL_WANT_READ;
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

// The system's trusted certificates once read, for the next connections:
// reading them takes milliseconds each time. A connection takes a copy for
// its handshake alone (checking a signature writes into the authority's
// key), so a few are kept, for as long as the file they came from is the
// same.
typedef struct TrustedRoots {
    mbedtls_x509_crt chain;
    const char *file;
    time_t changed;
    long long size;
} TrustedRoots;

enum { ROOTS_KEPT = 4 };
static pthread_mutex_t roots_lock = PTHREAD_MUTEX_INITIALIZER;
static TrustedRoots *roots_kept[ROOTS_KEPT];

static void roots_free(TrustedRoots *roots) {
    if (roots != NULL) {
        mbedtls_x509_crt_free(&roots->chain);
        free(roots);
    }
}

// One kept earlier whose file has not changed since, or NULL.
static TrustedRoots *roots_take(void) {
    for (;;) {
        TrustedRoots *found = NULL;
        pthread_mutex_lock(&roots_lock);
        for (int index = 0; index < ROOTS_KEPT && found == NULL; index++) {
            found = roots_kept[index];
            roots_kept[index] = NULL;
        }
        pthread_mutex_unlock(&roots_lock);
        struct stat now;
        if (found == NULL || found->file == NULL ||
            (stat(found->file, &now) == 0 && now.st_mtime == found->changed &&
             (long long)now.st_size == found->size)) {
            return found;
        }
        roots_free(found);
    }
}

static void roots_give(TrustedRoots *roots) {
    pthread_mutex_lock(&roots_lock);
    for (int index = 0; index < ROOTS_KEPT && roots != NULL; index++) {
        if (roots_kept[index] == NULL) {
            roots_kept[index] = roots;
            roots = NULL;
        }
    }
    pthread_mutex_unlock(&roots_lock);
    roots_free(roots);
}

#ifdef DESTRIER_WINDOWS
#include <wincrypt.h>

// Windows keeps no bundle file: the trusted authorities are those of the
// system's "ROOT" store. The count read, or -1 when none could be.
static int windows_roots(mbedtls_x509_crt *roots) {
    HCERTSTORE store = CertOpenSystemStoreW(0, L"ROOT");
    if (store == NULL) {
        return -1;
    }
    int count = 0;
    PCCERT_CONTEXT each = NULL;
    while ((each = CertEnumCertificatesInStore(store, each)) != NULL) {
        if ((each->dwCertEncodingType & X509_ASN_ENCODING) != 0 &&
            mbedtls_x509_crt_parse_der(roots, each->pbCertEncoded, each->cbCertEncoded) == 0) {
            count++;
        }
    }
    CertCloseStore(store, 0);
    return count > 0 ? count : -1;
}
#endif

#ifdef DESTRIER_IOS
#include <CoreFoundation/CoreFoundation.h>
#include <Security/Security.h>

// iOS keeps no certificate file an app can read: the server's chain is
// checked by the system (its trusted authorities, the user's added ones,
// revocation), as Safari checks it. NULL when trusted, else why not.
static char *ios_check_chain(mbedtls_ssl_context *ssl, const char *host, int verify) {
    const mbedtls_x509_crt *chain = mbedtls_ssl_get_peer_cert(ssl);
    if (chain == NULL) {
        return strdup("the server sent no certificate");
    }
    CFMutableArrayRef certificates = CFArrayCreateMutable(NULL, 0, &kCFTypeArrayCallBacks);
    for (const mbedtls_x509_crt *each = chain; each != NULL && each->raw.len > 0;
         each = each->next) {
        CFDataRef der = CFDataCreate(NULL, each->raw.p, (CFIndex)each->raw.len);
        SecCertificateRef certificate = SecCertificateCreateWithData(NULL, der);
        CFRelease(der);
        if (certificate != NULL) {
            CFArrayAppendValue(certificates, certificate);
            CFRelease(certificate);
        }
    }
    CFStringRef name = verify == 2 && host != NULL
                           ? CFStringCreateWithCString(NULL, host, kCFStringEncodingUTF8)
                           : NULL;
    SecPolicyRef policy = SecPolicyCreateSSL(true, name);
    SecTrustRef trust = NULL;
    char *problem = NULL;
    if (CFArrayGetCount(certificates) == 0 ||
        SecTrustCreateWithCertificates(certificates, policy, &trust) != errSecSuccess) {
        problem = strdup("the server's certificate cannot be read");
    } else {
        CFErrorRef failure = NULL;
        if (!SecTrustEvaluateWithError(trust, &failure)) {
            char reason[512] = "not trusted by the system";
            if (failure != NULL) {
                CFStringRef description = CFErrorCopyDescription(failure);
                if (description != NULL) {
                    CFStringGetCString(description, reason, sizeof reason,
                                       kCFStringEncodingUTF8);
                    CFRelease(description);
                }
                CFRelease(failure);
            }
            size_t size = strlen(reason) + 64;
            problem = malloc(size);
            if (problem != NULL) {
                snprintf(problem, size, "the server's certificate is not trusted: %s", reason);
            }
        }
    }
    if (trust != NULL) {
        CFRelease(trust);
    }
    CFRelease(policy);
    if (name != NULL) {
        CFRelease(name);
    }
    CFRelease(certificates);
    return problem;
}
#endif

// Reads the system's trusted certificates; NULL when there are none.
static TrustedRoots *roots_read(void) {
    TrustedRoots *roots = calloc(1, sizeof *roots);
    if (roots == NULL) {
        return NULL;
    }
    mbedtls_x509_crt_init(&roots->chain);
    int loaded = -1;
    for (int index = 0; root_files[index] != NULL && loaded < 0; index++) {
        struct stat now;
        if (stat(root_files[index], &now) == 0) {
            loaded = mbedtls_x509_crt_parse_file(&roots->chain, root_files[index]);
            roots->file = root_files[index];
            roots->changed = now.st_mtime;
            roots->size = (long long)now.st_size;
        }
    }
    if (loaded < 0) {
        roots->file = NULL;
    }
#ifdef DESTRIER_WINDOWS
    if (loaded < 0) {
        loaded = windows_roots(&roots->chain);
    }
#endif
#ifdef __ANDROID__
    // Android keeps the authorities one file each: the updatable ones
    // (Android 14), then the system's.
    static const char *const android_roots[] = {
        "/apex/com.android.conscrypt/cacerts", "/system/etc/security/cacerts", NULL};
    for (int index = 0; android_roots[index] != NULL && loaded < 0; index++) {
        // Its count of files it could not read, or below 0 on failure.
        if (access(android_roots[index], R_OK) == 0 &&
            mbedtls_x509_crt_parse_path(&roots->chain, android_roots[index]) >= 0 &&
            roots->chain.version != 0) {
            loaded = 1;
        }
    }
#endif
    if (loaded < 0) {
        roots_free(roots);
        return NULL;
    }
    return roots;
}

void destrier_tls_end(DestrierTls *tls) {
    if (tls == NULL) {
        return;
    }
    roots_give(tls->trusted);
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
#ifdef DESTRIER_IOS
    // Without a file of its own, the system checks the chain after the
    // handshake (ios_check_chain).
    bool system_checks = verify > 0 && root_file == NULL;
#else
    bool system_checks = false;
#endif
    if (system_checks) {
        mbedtls_ssl_conf_authmode(&tls->config, MBEDTLS_SSL_VERIFY_NONE);
    } else if (verify > 0) {
        if (root_file != NULL) {
            int loaded = mbedtls_x509_crt_parse_file(&tls->roots, root_file);
            if (loaded < 0) {
                char doing[512];
                snprintf(doing, sizeof doing, "cannot read the certificates in %s", root_file);
                *error = tls_failure(doing, loaded);
                destrier_tls_end(tls);
                return NULL;
            }
        } else {
            tls->trusted = roots_take();
            if (tls->trusted == NULL) {
                tls->trusted = roots_read();
            }
            if (tls->trusted == NULL) {
                *error = strdup("cannot find the system's trusted certificates to check the "
                                "server's; give a file with sslrootcert=path");
                destrier_tls_end(tls);
                return NULL;
            }
        }
        mbedtls_ssl_conf_ca_chain(
            &tls->config, tls->trusted != NULL ? &tls->trusted->chain : &tls->roots, NULL);
        mbedtls_ssl_conf_authmode(&tls->config, MBEDTLS_SSL_VERIFY_REQUIRED);
    } else {
        mbedtls_ssl_conf_authmode(&tls->config, MBEDTLS_SSL_VERIFY_NONE);
    }
    result = mbedtls_ssl_setup(&tls->ssl, &tls->config);
    if (result == 0) {
        // Without a name to check, the name check is skipped on purpose
        // (when the system checks the chain, the name is still sent).
        result = mbedtls_ssl_set_hostname(&tls->ssl,
                                          verify == 2 || system_checks ? host : NULL);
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
#ifdef DESTRIER_IOS
    if (system_checks) {
        char *problem = ios_check_chain(&tls->ssl, host, verify);
        if (problem != NULL) {
            *error = problem;
            destrier_tls_end(tls);
            return NULL;
        }
    }
#endif
    // Only the handshake reads the authorities.
    mbedtls_ssl_conf_ca_chain(&tls->config, NULL, NULL);
    roots_give(tls->trusted);
    tls->trusted = NULL;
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

// Receives some bytes: how many, 0 when the other side closed the connection,
// -1 when it failed, or for a server's connection -2 when no more has come.
long destrier_tls_receive(DestrierTls *tls, unsigned char *bytes, size_t length) {
    for (;;) {
        int received = mbedtls_ssl_read(&tls->ssl, bytes, length);
        if (received == MBEDTLS_ERR_SSL_WANT_READ && tls->ready_only) {
            return -2;
        }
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

// Makes ready for TLS on an accepted connection, whose handshake
// `destrier_tls_shake` then does; NULL when that cannot be.
DestrierTls *destrier_tls_accept(DestrierTlsServer *server, int socket) {
    DestrierTls *tls = calloc(1, sizeof(DestrierTls));
    if (tls == NULL) {
        return NULL;
    }
    tls->socket = socket;
    tls->ready_only = true;
    mbedtls_ssl_init(&tls->ssl);
    mbedtls_ssl_config_init(&tls->config);  // unused: the server's is shared
    mbedtls_x509_crt_init(&tls->roots);
    if (mbedtls_ssl_setup(&tls->ssl, &server->config) != 0) {
        destrier_tls_end(tls);
        return NULL;
    }
    mbedtls_ssl_set_bio(&tls->ssl, tls, tls_send, tls_receive, NULL);
    return tls;
}

// Goes on with a server's handshake as far as what has come allows: 1 once it
// is done, 0 when more must come, -1 when it failed.
int destrier_tls_shake(DestrierTls *tls) {
    for (;;) {
        int result = mbedtls_ssl_handshake(&tls->ssl);
        if (result == 0) {
            return 1;
        }
        if (result == MBEDTLS_ERR_SSL_WANT_READ) {
            return 0;
        }
        if (result != MBEDTLS_ERR_SSL_WANT_WRITE) {
            return -1;
        }
    }
}
