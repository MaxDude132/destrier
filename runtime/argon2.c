// Argon2id (RFC 9106) and the BLAKE2b hash it is built on (RFC 7693), for
// `security.hash_password`.
//
// Compiled with the bundled libraries when `dst` is built (see build.rs);
// the runtime's security part (security.c) calls `destrier_argon2id` only.

#include <stdint.h>
#include <stdlib.h>
#include <string.h>

// ----- BLAKE2b ----------------------------------------------------------------------

typedef struct Blake2b {
    uint64_t h[8];
    uint64_t t[2];
    unsigned char buffer[128];
    size_t filled;
    size_t out_length;
} Blake2b;

static const uint64_t blake2b_iv[8] = {
    0x6a09e667f3bcc908ULL, 0xbb67ae8584caa73bULL, 0x3c6ef372fe94f82bULL,
    0xa54ff53a5f1d36f1ULL, 0x510e527fade682d1ULL, 0x9b05688c2b3e6c1fULL,
    0x1f83d9abfb41bd6bULL, 0x5be0cd19137e2179ULL,
};

static const unsigned char blake2b_sigma[12][16] = {
    {0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15},
    {14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3},
    {11, 8, 12, 0, 5, 2, 15, 13, 10, 14, 3, 6, 7, 1, 9, 4},
    {7, 9, 3, 1, 13, 12, 11, 14, 2, 6, 5, 10, 4, 0, 15, 8},
    {9, 0, 5, 7, 2, 4, 10, 15, 14, 1, 11, 12, 6, 8, 3, 13},
    {2, 12, 6, 10, 0, 11, 8, 3, 4, 13, 7, 5, 15, 14, 1, 9},
    {12, 5, 1, 15, 14, 13, 4, 10, 0, 7, 6, 3, 9, 2, 8, 11},
    {13, 11, 7, 14, 12, 1, 3, 9, 5, 0, 15, 4, 8, 6, 2, 10},
    {6, 15, 14, 9, 11, 3, 0, 8, 12, 2, 13, 7, 1, 4, 10, 5},
    {10, 2, 8, 4, 7, 6, 1, 5, 15, 11, 9, 14, 3, 12, 13, 0},
    {0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15},
    {14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3},
};

static uint64_t load64(const unsigned char *bytes) {
    uint64_t value = 0;
    for (int index = 7; index >= 0; index--) {
        value = (value << 8) | bytes[index];
    }
    return value;
}

static void store64(unsigned char *bytes, uint64_t value) {
    for (int index = 0; index < 8; index++) {
        bytes[index] = (unsigned char)(value >> (8 * index));
    }
}

static void store32(unsigned char *bytes, uint32_t value) {
    for (int index = 0; index < 4; index++) {
        bytes[index] = (unsigned char)(value >> (8 * index));
    }
}

static uint64_t rotate_right(uint64_t value, int count) {
    return (value >> count) | (value << (64 - count));
}

static void blake2b_compress(Blake2b *state, const unsigned char block[128], int last) {
    uint64_t m[16];
    uint64_t v[16];
    for (int index = 0; index < 16; index++) {
        m[index] = load64(block + 8 * index);
    }
    for (int index = 0; index < 8; index++) {
        v[index] = state->h[index];
        v[index + 8] = blake2b_iv[index];
    }
    v[12] ^= state->t[0];
    v[13] ^= state->t[1];
    if (last) {
        v[14] = ~v[14];
    }
#define BLAKE2B_G(a, b, c, d, x, y)              \
    do {                                         \
        v[a] = v[a] + v[b] + (x);                \
        v[d] = rotate_right(v[d] ^ v[a], 32);    \
        v[c] = v[c] + v[d];                      \
        v[b] = rotate_right(v[b] ^ v[c], 24);    \
        v[a] = v[a] + v[b] + (y);                \
        v[d] = rotate_right(v[d] ^ v[a], 16);    \
        v[c] = v[c] + v[d];                      \
        v[b] = rotate_right(v[b] ^ v[c], 63);    \
    } while (0)
    for (int round = 0; round < 12; round++) {
        const unsigned char *s = blake2b_sigma[round];
        BLAKE2B_G(0, 4, 8, 12, m[s[0]], m[s[1]]);
        BLAKE2B_G(1, 5, 9, 13, m[s[2]], m[s[3]]);
        BLAKE2B_G(2, 6, 10, 14, m[s[4]], m[s[5]]);
        BLAKE2B_G(3, 7, 11, 15, m[s[6]], m[s[7]]);
        BLAKE2B_G(0, 5, 10, 15, m[s[8]], m[s[9]]);
        BLAKE2B_G(1, 6, 11, 12, m[s[10]], m[s[11]]);
        BLAKE2B_G(2, 7, 8, 13, m[s[12]], m[s[13]]);
        BLAKE2B_G(3, 4, 9, 14, m[s[14]], m[s[15]]);
    }
#undef BLAKE2B_G
    for (int index = 0; index < 8; index++) {
        state->h[index] ^= v[index] ^ v[index + 8];
    }
}

static void blake2b_start(Blake2b *state, size_t out_length) {
    memset(state, 0, sizeof *state);
    for (int index = 0; index < 8; index++) {
        state->h[index] = blake2b_iv[index];
    }
    // No key, fan-out and depth 1.
    state->h[0] ^= 0x01010000ULL ^ (uint64_t)out_length;
    state->out_length = out_length;
}

static void blake2b_add(Blake2b *state, const void *input, size_t length) {
    const unsigned char *bytes = input;
    while (length > 0) {
        // The last block is compressed only at the end.
        if (state->filled == 128) {
            state->t[0] += 128;
            if (state->t[0] < 128) {
                state->t[1]++;
            }
            blake2b_compress(state, state->buffer, 0);
            state->filled = 0;
        }
        size_t take = 128 - state->filled;
        if (take > length) {
            take = length;
        }
        memcpy(state->buffer + state->filled, bytes, take);
        state->filled += take;
        bytes += take;
        length -= take;
    }
}

static void blake2b_finish(Blake2b *state, unsigned char *out) {
    state->t[0] += state->filled;
    if (state->t[0] < state->filled) {
        state->t[1]++;
    }
    memset(state->buffer + state->filled, 0, 128 - state->filled);
    blake2b_compress(state, state->buffer, 1);
    unsigned char full[64];
    for (int index = 0; index < 8; index++) {
        store64(full + 8 * index, state->h[index]);
    }
    memcpy(out, full, state->out_length);
}

// BLAKE2b of `length` bytes, `out_length` (1 to 64) bytes long.
void destrier_blake2b(const void *input, size_t length, unsigned char *out, size_t out_length) {
    Blake2b state;
    blake2b_start(&state, out_length);
    blake2b_add(&state, input, length);
    blake2b_finish(&state, out);
}

// ----- Argon2 -------------------------------------------------------------------------

#define ARGON2_BLOCK 1024
#define ARGON2_WORDS 128
#define ARGON2_SYNC_POINTS 4

typedef struct Argon2Block {
    uint64_t v[ARGON2_WORDS];
} Argon2Block;

// H': BLAKE2b stretched to any length (RFC 9106, 3.3).
static void argon2_long_hash(unsigned char *out, uint32_t out_length, const void *input,
                             size_t length) {
    unsigned char prefix[4];
    store32(prefix, out_length);
    if (out_length <= 64) {
        Blake2b state;
        blake2b_start(&state, out_length);
        blake2b_add(&state, prefix, 4);
        blake2b_add(&state, input, length);
        blake2b_finish(&state, out);
        return;
    }
    unsigned char v[64];
    Blake2b state;
    blake2b_start(&state, 64);
    blake2b_add(&state, prefix, 4);
    blake2b_add(&state, input, length);
    blake2b_finish(&state, v);
    memcpy(out, v, 32);
    out += 32;
    uint32_t left = out_length - 32;
    while (left > 64) {
        destrier_blake2b(v, 64, v, 64);
        memcpy(out, v, 32);
        out += 32;
        left -= 32;
    }
    unsigned char last[64];
    destrier_blake2b(v, 64, last, left);
    memcpy(out, last, left);
}

static uint64_t blamka(uint64_t x, uint64_t y) {
    return x + y + 2 * (x & 0xFFFFFFFFULL) * (y & 0xFFFFFFFFULL);
}

#define ARGON2_G(a, b, c, d)                     \
    do {                                         \
        a = blamka(a, b);                        \
        d = rotate_right(d ^ a, 32);             \
        c = blamka(c, d);                        \
        b = rotate_right(b ^ c, 24);             \
        a = blamka(a, b);                        \
        d = rotate_right(d ^ a, 16);             \
        c = blamka(c, d);                        \
        b = rotate_right(b ^ c, 63);             \
    } while (0)

#define ARGON2_ROUND(v0, v1, v2, v3, v4, v5, v6, v7, v8, v9, v10, v11, v12, v13, v14, v15) \
    do {                                                                                   \
        ARGON2_G(v0, v4, v8, v12);                                                         \
        ARGON2_G(v1, v5, v9, v13);                                                         \
        ARGON2_G(v2, v6, v10, v14);                                                        \
        ARGON2_G(v3, v7, v11, v15);                                                        \
        ARGON2_G(v0, v5, v10, v15);                                                        \
        ARGON2_G(v1, v6, v11, v12);                                                        \
        ARGON2_G(v2, v7, v8, v13);                                                         \
        ARGON2_G(v3, v4, v9, v14);                                                         \
    } while (0)

// The compression function G: `next` becomes G(previous, reference), or is
// XORed with it when `with_xor` (passes after the first).
static void argon2_fill(const Argon2Block *previous, const Argon2Block *reference,
                        Argon2Block *next, int with_xor) {
    Argon2Block r;
    Argon2Block kept;
    for (int index = 0; index < ARGON2_WORDS; index++) {
        r.v[index] = previous->v[index] ^ reference->v[index];
    }
    kept = r;
    if (with_xor) {
        for (int index = 0; index < ARGON2_WORDS; index++) {
            kept.v[index] ^= next->v[index];
        }
    }
    uint64_t *v = r.v;
    for (int row = 0; row < 8; row++) {
        uint64_t *w = v + 16 * row;
        ARGON2_ROUND(w[0], w[1], w[2], w[3], w[4], w[5], w[6], w[7], w[8], w[9], w[10], w[11],
                     w[12], w[13], w[14], w[15]);
    }
    for (int column = 0; column < 8; column++) {
        int i = 2 * column;
        ARGON2_ROUND(v[i], v[i + 1], v[i + 16], v[i + 17], v[i + 32], v[i + 33], v[i + 48],
                     v[i + 49], v[i + 64], v[i + 65], v[i + 80], v[i + 81], v[i + 96], v[i + 97],
                     v[i + 112], v[i + 113]);
    }
    for (int index = 0; index < ARGON2_WORDS; index++) {
        next->v[index] = kept.v[index] ^ r.v[index];
    }
}

typedef struct Argon2 {
    Argon2Block *memory;
    uint32_t passes;
    uint32_t lanes;
    uint32_t lane_length;
    uint32_t segment_length;
    uint32_t blocks;
} Argon2;

static void argon2_next_addresses(Argon2Block *address, Argon2Block *input,
                                  const Argon2Block *zero) {
    input->v[6]++;
    argon2_fill(zero, input, address, 0);
    argon2_fill(zero, address, address, 0);
}

static uint32_t argon2_index(const Argon2 *instance, uint32_t pass, uint32_t slice,
                             uint32_t index, uint32_t random, int same_lane) {
    uint32_t area;
    if (pass == 0) {
        if (slice == 0) {
            area = index - 1;
        } else if (same_lane) {
            area = slice * instance->segment_length + index - 1;
        } else {
            area = slice * instance->segment_length + (index == 0 ? (uint32_t)-1 : 0);
        }
    } else if (same_lane) {
        area = instance->lane_length - instance->segment_length + index - 1;
    } else {
        area = instance->lane_length - instance->segment_length + (index == 0 ? (uint32_t)-1 : 0);
    }
    uint64_t relative = random;
    relative = (relative * relative) >> 32;
    relative = area - 1 - (((uint64_t)area * relative) >> 32);
    uint32_t start = 0;
    if (pass != 0) {
        start = slice == ARGON2_SYNC_POINTS - 1 ? 0 : (slice + 1) * instance->segment_length;
    }
    return (uint32_t)((start + relative) % instance->lane_length);
}

static void argon2_segment(Argon2 *instance, uint32_t pass, uint32_t lane, uint32_t slice) {
    // Argon2id: the first half of the first pass is data-independent.
    int independent = pass == 0 && slice < ARGON2_SYNC_POINTS / 2;
    Argon2Block zero = {{0}};
    Argon2Block input = {{0}};
    Argon2Block address = {{0}};
    if (independent) {
        input.v[0] = pass;
        input.v[1] = lane;
        input.v[2] = slice;
        input.v[3] = instance->blocks;
        input.v[4] = instance->passes;
        input.v[5] = 2;  // Argon2id
    }
    uint32_t start = 0;
    if (pass == 0 && slice == 0) {
        start = 2;
        if (independent) {
            argon2_next_addresses(&address, &input, &zero);
        }
    }
    uint32_t current = lane * instance->lane_length + slice * instance->segment_length + start;
    uint32_t previous = current % instance->lane_length == 0
                            ? current + instance->lane_length - 1
                            : current - 1;
    for (uint32_t index = start; index < instance->segment_length; index++, current++, previous++) {
        if (current % instance->lane_length == 1) {
            previous = current - 1;
        }
        uint64_t random;
        if (independent) {
            if (index % ARGON2_WORDS == 0) {
                argon2_next_addresses(&address, &input, &zero);
            }
            random = address.v[index % ARGON2_WORDS];
        } else {
            random = instance->memory[previous].v[0];
        }
        uint32_t reference_lane = (uint32_t)((random >> 32) % instance->lanes);
        if (pass == 0 && slice == 0) {
            reference_lane = lane;
        }
        uint32_t reference_index = argon2_index(instance, pass, slice, index,
                                                (uint32_t)(random & 0xFFFFFFFFULL),
                                                reference_lane == lane);
        Argon2Block *reference =
            &instance->memory[instance->lane_length * reference_lane + reference_index];
        argon2_fill(&instance->memory[previous], reference, &instance->memory[current], pass != 0);
    }
}

static void argon2_add32(Blake2b *state, uint32_t value) {
    unsigned char bytes[4];
    store32(bytes, value);
    blake2b_add(state, bytes, 4);
}

// Argon2id with `passes` passes over `memory_kib` KiB in `lanes` lanes,
// giving a `tag_length`-byte tag. 0 when done, -1 when the parameters are
// out of range or memory is short.
int destrier_argon2id(const unsigned char *password, size_t password_length,
                    const unsigned char *salt, size_t salt_length, const unsigned char *secret,
                    size_t secret_length, const unsigned char *data, size_t data_length,
                    uint32_t passes, uint32_t memory_kib, uint32_t lanes, unsigned char *tag,
                    uint32_t tag_length) {
    if (passes < 1 || lanes < 1 || lanes > 0xFFFFFF || tag_length < 4 ||
        memory_kib < 8 * lanes || salt_length < 8) {
        return -1;
    }
    Argon2 instance;
    instance.passes = passes;
    instance.lanes = lanes;
    instance.segment_length = memory_kib / (lanes * ARGON2_SYNC_POINTS);
    instance.lane_length = instance.segment_length * ARGON2_SYNC_POINTS;
    instance.blocks = instance.lane_length * lanes;
    instance.memory = calloc(instance.blocks, sizeof(Argon2Block));
    if (instance.memory == NULL) {
        return -1;
    }

    // H0.
    unsigned char seed[72];
    Blake2b state;
    blake2b_start(&state, 64);
    argon2_add32(&state, lanes);
    argon2_add32(&state, tag_length);
    argon2_add32(&state, memory_kib);
    argon2_add32(&state, passes);
    argon2_add32(&state, 0x13);
    argon2_add32(&state, 2);
    argon2_add32(&state, (uint32_t)password_length);
    blake2b_add(&state, password, password_length);
    argon2_add32(&state, (uint32_t)salt_length);
    blake2b_add(&state, salt, salt_length);
    argon2_add32(&state, (uint32_t)secret_length);
    blake2b_add(&state, secret, secret_length);
    argon2_add32(&state, (uint32_t)data_length);
    blake2b_add(&state, data, data_length);
    blake2b_finish(&state, seed);

    // The first two blocks of each lane.
    unsigned char bytes[ARGON2_BLOCK];
    for (uint32_t lane = 0; lane < lanes; lane++) {
        for (uint32_t which = 0; which < 2; which++) {
            store32(seed + 64, which);
            store32(seed + 68, lane);
            argon2_long_hash(bytes, ARGON2_BLOCK, seed, sizeof seed);
            Argon2Block *block = &instance.memory[lane * instance.lane_length + which];
            for (int index = 0; index < ARGON2_WORDS; index++) {
                block->v[index] = load64(bytes + 8 * index);
            }
        }
    }

    for (uint32_t pass = 0; pass < passes; pass++) {
        for (uint32_t slice = 0; slice < ARGON2_SYNC_POINTS; slice++) {
            for (uint32_t lane = 0; lane < lanes; lane++) {
                argon2_segment(&instance, pass, lane, slice);
            }
        }
    }

    // The last block of every lane, XORed, hashed to the tag.
    Argon2Block last = instance.memory[instance.lane_length - 1];
    for (uint32_t lane = 1; lane < lanes; lane++) {
        const Argon2Block *block = &instance.memory[lane * instance.lane_length + instance.lane_length - 1];
        for (int index = 0; index < ARGON2_WORDS; index++) {
            last.v[index] ^= block->v[index];
        }
    }
    for (int index = 0; index < ARGON2_WORDS; index++) {
        store64(bytes + 8 * index, last.v[index]);
    }
    argon2_long_hash(tag, tag_length, bytes, ARGON2_BLOCK);
    memset(instance.memory, 0, (size_t)instance.blocks * sizeof(Argon2Block));
    free(instance.memory);
    memset(seed, 0, sizeof seed);
    return 0;
}
