// The `zip` module: ZIP archives written and read, and the CRC-32 they
// need. Included at the end of runtime.c when the program calls `zip_run`,
// in pages too: it needs nothing but memory.
//
// The archive itself is put together in library/zip.dst; here are its
// parts: a file's entry (its header, then its bytes, compressed or not),
// the list of an archive's files, and a file taken out of it.
//
// Compression is DEFLATE: matches found through chains of positions with
// the same three bytes, each put off by one byte when the next one is
// longer, then blocks with Huffman codes of their own. A block that would
// not get smaller is stored as it is.

// ----- CRC-32 ----------------------------------------------------------------

static uint32_t zip_crc(const unsigned char *bytes, size_t length) {
    // Eight bytes at a time ("slicing by 8"). Made at each call, which takes
    // some microseconds and needs no lock.
    uint32_t table[8][256];
    for (uint32_t i = 0; i < 256; i++) {
        uint32_t value = i;
        for (int bit = 0; bit < 8; bit++) {
            value = (value >> 1) ^ (0xEDB88320u & (0u - (value & 1)));
        }
        table[0][i] = value;
    }
    for (int slice = 1; slice < 8; slice++) {
        for (int i = 0; i < 256; i++) {
            uint32_t before = table[slice - 1][i];
            table[slice][i] = (before >> 8) ^ table[0][before & 0xFF];
        }
    }
    uint32_t crc = 0xFFFFFFFFu;
    size_t at = 0;
    for (; at + 8 <= length; at += 8) {
        const unsigned char *p = bytes + at;
        crc ^= (uint32_t)p[0] | (uint32_t)p[1] << 8 | (uint32_t)p[2] << 16 | (uint32_t)p[3] << 24;
        crc = table[7][crc & 0xFF] ^ table[6][(crc >> 8) & 0xFF] ^ table[5][(crc >> 16) & 0xFF] ^
              table[4][crc >> 24] ^ table[3][p[4]] ^ table[2][p[5]] ^ table[1][p[6]] ^ table[0][p[7]];
    }
    for (; at < length; at++) {
        crc = table[0][(crc ^ bytes[at]) & 0xFF] ^ (crc >> 8);
    }
    return ~crc;
}

// ----- DEFLATE: what both ways share -----------------------------------------

#define ZIP_WINDOW 32768
#define ZIP_CODES 288
#define ZIP_DISTANCES 30

static const uint16_t zip_length_base[29] = {3,  4,  5,  6,  7,  8,  9,  10, 11,  13,  15,  17,  19,  23, 27,
                                             31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258};
static const uint8_t zip_length_extra[29] = {0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2,
                                             2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0};
static const uint16_t zip_distance_base[ZIP_DISTANCES] = {
    1,   2,   3,   4,   5,   7,    9,    13,   17,   25,   33,   49,   65,    97,    129,
    193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577};
static const uint8_t zip_distance_extra[ZIP_DISTANCES] = {0, 0, 0, 0, 1, 1, 2, 2,  3,  3,  4,  4,  5,  5,  6,
                                                          6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13};
// The order code lengths of the code lengths are written in.
static const uint8_t zip_order[19] = {16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15};

static void zip_fixed_lengths(uint8_t *codes, uint8_t *distances) {
    for (int i = 0; i < ZIP_CODES; i++) {
        codes[i] = i < 144 ? 8 : i < 256 ? 9 : i < 280 ? 7 : 8;
    }
    memset(distances, 5, ZIP_DISTANCES);
}

// ----- Compressing -----------------------------------------------------------

// The compressed bytes, never more than `room` of them: a file that does not
// get smaller is stored.
typedef struct {
    unsigned char *bytes;
    size_t length;
    size_t room;
    uint64_t bits;
    int held;
    bool full;
} ZipOut;

static void zip_put(ZipOut *out, uint32_t value, int count) {
    out->bits |= (uint64_t)value << out->held;
    out->held += count;
    while (out->held >= 8) {
        if (out->length < out->room) {
            out->bytes[out->length++] = (unsigned char)out->bits;
        } else {
            out->full = true;
        }
        out->bits >>= 8;
        out->held -= 8;
    }
}

typedef struct {
    uint32_t count;
    uint16_t symbol;
} ZipCount;

static int zip_by_count(const void *left, const void *right) {
    const ZipCount *a = left;
    const ZipCount *b = right;
    if (a->count != b->count) {
        return a->count < b->count ? -1 : 1;
    }
    return (int)a->symbol - (int)b->symbol;
}

// The lengths of the best Huffman code for symbols seen `counts` times, none
// longer than `longest` bits.
static void zip_code_lengths(const uint32_t *counts, int symbols, int longest, uint8_t *lengths) {
    ZipCount used[ZIP_CODES];
    int64_t tree[ZIP_CODES] = {0};
    int n = 0;
    memset(lengths, 0, (size_t)symbols);
    for (int i = 0; i < symbols; i++) {
        if (counts[i] > 0) {
            used[n++] = (ZipCount){counts[i], (uint16_t)i};
        }
    }
    if (n == 0) {
        return;
    }
    if (n == 1) {
        lengths[used[0].symbol] = 1;
        return;
    }
    qsort(used, (size_t)n, sizeof *used, zip_by_count);
    // Moffat and Katajainen's construction, in place: weights, then the
    // parent of each inner node, then depths.
    for (int i = 0; i < n; i++) {
        tree[i] = used[i].count;
    }
    tree[0] += tree[1];
    int root = 0;
    int leaf = 2;
    for (int next = 1; next < n - 1; next++) {
        if (leaf >= n || tree[root] < tree[leaf]) {
            tree[next] = tree[root];
            tree[root++] = next;
        } else {
            tree[next] = tree[leaf++];
        }
        if (leaf >= n || (root < next && tree[root] < tree[leaf])) {
            tree[next] += tree[root];
            tree[root++] = next;
        } else {
            tree[next] += tree[leaf++];
        }
    }
    int of_length[ZIP_CODES + 1] = {0};
    tree[n - 2] = 0;
    for (int next = n - 3; next >= 0; next--) {
        tree[next] = tree[tree[next]] + 1;
    }
    int open = 1;
    int depth = 0;
    root = n - 2;
    while (open > 0) {
        int inner = 0;
        while (root >= 0 && tree[root] == depth) {
            inner++;
            root--;
        }
        of_length[depth] += open - inner;
        open = 2 * inner;
        depth++;
    }
    // Codes too long are made shorter, at the cost of the longest others.
    for (int i = longest + 1; i <= ZIP_CODES; i++) {
        of_length[longest] += of_length[i];
    }
    int64_t total = 0;
    for (int i = 1; i <= longest; i++) {
        total += (int64_t)of_length[i] << (longest - i);
    }
    while (total > (int64_t)1 << longest) {
        of_length[longest]--;
        for (int i = longest - 1; i > 0; i--) {
            if (of_length[i] > 0) {
                of_length[i]--;
                of_length[i + 1] += 2;
                break;
            }
        }
        total--;
    }
    // The symbols seen most get the shortest codes.
    int next = n - 1;
    for (int length = 1; length <= longest; length++) {
        for (int i = 0; i < of_length[length]; i++) {
            lengths[used[next--].symbol] = (uint8_t)length;
        }
    }
}

// The codes of the lengths, their bits reversed as DEFLATE writes them.
static void zip_codes(const uint8_t *lengths, int symbols, uint16_t *codes) {
    uint32_t of_length[16] = {0};
    uint32_t next[16] = {0};
    for (int i = 0; i < symbols; i++) {
        of_length[lengths[i]]++;
    }
    of_length[0] = 0;
    for (int i = 1; i < 16; i++) {
        next[i] = (next[i - 1] + of_length[i - 1]) << 1;
    }
    for (int i = 0; i < symbols; i++) {
        uint32_t code = lengths[i] == 0 ? 0 : next[lengths[i]]++;
        uint32_t reversed = 0;
        for (int bit = 0; bit < lengths[i]; bit++) {
            reversed = reversed << 1 | ((code >> bit) & 1);
        }
        codes[i] = (uint16_t)reversed;
    }
}

static int zip_length_code(int length) {
    int code = 28;
    while (zip_length_base[code] > length) {
        code--;
    }
    return code;
}

static int zip_distance_code(int distance) {
    int code = ZIP_DISTANCES - 1;
    while (zip_distance_base[code] > distance) {
        code--;
    }
    return code;
}

#define ZIP_TOKENS 32768

typedef struct {
    // A byte (distance 0), or a match's length and how far back it starts.
    struct {
        uint16_t length;
        uint16_t distance;
    } tokens[ZIP_TOKENS];
    int count;
    // What the tokens stand for.
    size_t start;
    uint32_t codes[ZIP_CODES];
    uint32_t distances[ZIP_DISTANCES];
    // The last position with each hash, plus one, and before each position
    // the one with the same hash.
    uint32_t last[1 << 15];
    uint32_t before[ZIP_WINDOW];
    uint8_t length_codes[259];
} ZipState;

static size_t zip_coded_bits(const ZipState *state, const uint8_t *codes, const uint8_t *distances) {
    size_t bits = 0;
    for (int i = 0; i < 286; i++) {
        bits += (size_t)state->codes[i] * (codes[i] + (i > 256 ? zip_length_extra[i - 257] : 0));
    }
    for (int i = 0; i < ZIP_DISTANCES; i++) {
        bits += (size_t)state->distances[i] * (distances[i] + zip_distance_extra[i]);
    }
    return bits;
}

// Writes the tokens held as a block: stored, with the fixed codes or with
// its own, whichever is smallest.
static void zip_block(ZipState *state, const unsigned char *bytes, size_t end, bool final, ZipOut *out) {
    uint8_t lengths[ZIP_CODES + ZIP_DISTANCES];
    uint8_t distance_lengths[ZIP_DISTANCES];
    state->codes[256] = 1;
    zip_code_lengths(state->codes, 286, 15, lengths);
    zip_code_lengths(state->distances, ZIP_DISTANCES, 15, distance_lengths);
    int code_count = 286;
    while (code_count > 257 && lengths[code_count - 1] == 0) {
        code_count--;
    }
    int distance_count = ZIP_DISTANCES;
    while (distance_count > 1 && distance_lengths[distance_count - 1] == 0) {
        distance_count--;
    }
    size_t own_bits = zip_coded_bits(state, lengths, distance_lengths);
    // Both lists of lengths in one, their runs written with 16, 17 and 18.
    memcpy(lengths + code_count, distance_lengths, (size_t)distance_count);
    int total = code_count + distance_count;
    struct {
        uint8_t symbol;
        uint8_t extra;
    } runs[ZIP_CODES + ZIP_DISTANCES];
    int run_count = 0;
    uint32_t run_counts[19] = {0};
    for (int at = 0; at < total;) {
        int same = 1;
        while (at + same < total && lengths[at + same] == lengths[at]) {
            same++;
        }
        int symbol = lengths[at];
        int extra = 0;
        int taken = 1;
        if (symbol == 0 && same >= 3) {
            taken = same > 138 ? 138 : same;
            symbol = taken >= 11 ? 18 : 17;
            extra = taken - (taken >= 11 ? 11 : 3);
        } else if (at > 0 && lengths[at - 1] == symbol && same >= 3) {
            taken = same > 6 ? 6 : same;
            symbol = 16;
            extra = taken - 3;
        }
        runs[run_count].symbol = (uint8_t)symbol;
        runs[run_count++].extra = (uint8_t)extra;
        run_counts[symbol]++;
        at += taken;
    }
    // Readers want a whole code here: two symbols at least.
    for (int i = 0, seen = 0; i < 19 && seen < 2; i++) {
        seen = 0;
        for (int j = 0; j < 19; j++) {
            seen += run_counts[j] > 0;
        }
        if (seen < 2 && run_counts[i] == 0) {
            run_counts[i] = 1;
        }
    }
    uint8_t run_lengths[19];
    zip_code_lengths(run_counts, 19, 7, run_lengths);
    int order_count = 19;
    while (order_count > 4 && run_lengths[zip_order[order_count - 1]] == 0) {
        order_count--;
    }
    own_bits += 14 + 3 * (size_t)order_count;
    for (int i = 0; i < run_count; i++) {
        int symbol = runs[i].symbol;
        own_bits += run_lengths[symbol] + (symbol == 16 ? 2 : symbol == 17 ? 3 : symbol == 18 ? 7 : 0);
    }
    uint8_t fixed_lengths[ZIP_CODES];
    uint8_t fixed_distances[ZIP_DISTANCES];
    zip_fixed_lengths(fixed_lengths, fixed_distances);
    size_t fixed_bits = zip_coded_bits(state, fixed_lengths, fixed_distances);
    size_t length = end - state->start;
    size_t stored_bits = (length / 65535 + 1) * 40 + length * 8;
    if (stored_bits <= own_bits && stored_bits <= fixed_bits) {
        size_t at = state->start;
        do {
            size_t piece = end - at > 65535 ? 65535 : end - at;
            zip_put(out, final && at + piece == end ? 1 : 0, 3);
            zip_put(out, 0, (8 - out->held % 8) % 8);
            zip_put(out, (uint32_t)piece, 16);
            zip_put(out, (uint32_t)piece ^ 0xFFFF, 16);
            for (size_t i = 0; i < piece; i++) {
                zip_put(out, bytes[at + i], 8);
            }
            at += piece;
        } while (at < end);
    } else {
        uint16_t codes[ZIP_CODES];
        uint16_t distance_codes[ZIP_DISTANCES];
        const uint8_t *used = lengths;
        const uint8_t *used_distances = distance_lengths;
        zip_put(out, final ? 1 : 0, 1);
        if (fixed_bits <= own_bits) {
            zip_put(out, 1, 2);
            used = fixed_lengths;
            used_distances = fixed_distances;
            zip_codes(used, ZIP_CODES, codes);
        } else {
            uint16_t run_codes[19];
            zip_codes(run_lengths, 19, run_codes);
            zip_put(out, 2, 2);
            zip_put(out, (uint32_t)(code_count - 257), 5);
            zip_put(out, (uint32_t)(distance_count - 1), 5);
            zip_put(out, (uint32_t)(order_count - 4), 4);
            for (int i = 0; i < order_count; i++) {
                zip_put(out, run_lengths[zip_order[i]], 3);
            }
            for (int i = 0; i < run_count; i++) {
                int symbol = runs[i].symbol;
                zip_put(out, run_codes[symbol], run_lengths[symbol]);
                if (symbol >= 16) {
                    zip_put(out, runs[i].extra, symbol == 16 ? 2 : symbol == 17 ? 3 : 7);
                }
            }
            zip_codes(used, code_count, codes);
        }
        zip_codes(used_distances, ZIP_DISTANCES, distance_codes);
        for (int i = 0; i < state->count; i++) {
            int value = state->tokens[i].length;
            int distance = state->tokens[i].distance;
            if (distance == 0) {
                zip_put(out, codes[value], used[value]);
                continue;
            }
            int code = state->length_codes[value];
            zip_put(out, codes[257 + code], used[257 + code]);
            zip_put(out, (uint32_t)(value - zip_length_base[code]), zip_length_extra[code]);
            code = zip_distance_code(distance);
            zip_put(out, distance_codes[code], used_distances[code]);
            zip_put(out, (uint32_t)(distance - zip_distance_base[code]), zip_distance_extra[code]);
        }
        zip_put(out, codes[256], used[256]);
    }
    state->count = 0;
    state->start = end;
    memset(state->codes, 0, sizeof state->codes);
    memset(state->distances, 0, sizeof state->distances);
}

static void zip_token(ZipState *state, int length, int distance) {
    state->tokens[state->count].length = (uint16_t)length;
    state->tokens[state->count].distance = (uint16_t)distance;
    state->count++;
    if (distance == 0) {
        state->codes[length]++;
    } else {
        state->codes[257 + state->length_codes[length]]++;
        state->distances[zip_distance_code(distance)]++;
    }
}

static uint32_t zip_hash(const unsigned char *p) {
    return (((uint32_t)p[0] | (uint32_t)p[1] << 8 | (uint32_t)p[2] << 16) * 2654435761u) >> 17;
}

static void zip_remember(ZipState *state, const unsigned char *bytes, size_t length, size_t at) {
    if (at + 3 <= length) {
        uint32_t hash = zip_hash(bytes + at);
        state->before[at % ZIP_WINDOW] = state->last[hash];
        state->last[hash] = (uint32_t)at + 1;
    }
}

// The longest match of the bytes at `at` with earlier ones, longer than
// `least`: its length (0 for none) and how far back it is.
static int zip_match(const ZipState *state, const unsigned char *bytes, size_t length, size_t at, int least,
                     int *distance) {
    if (at + 3 > length) {
        return 0;
    }
    int most = length - at > 258 ? 258 : (int)(length - at);
    int best = least < 2 ? 2 : least;
    int found = 0;
    uint32_t place = state->last[zip_hash(bytes + at)];
    for (int tries = 48; place > 0 && tries > 0 && best < most; tries--) {
        size_t from = place - 1;
        if (at - from > ZIP_WINDOW - 1) {
            break;
        }
        if (bytes[from + best] == bytes[at + best]) {
            int same = 0;
            while (same < most && bytes[from + same] == bytes[at + same]) {
                same++;
            }
            if (same > best) {
                best = same;
                found = same;
                *distance = (int)(at - from);
            }
        }
        place = state->before[from % ZIP_WINDOW];
    }
    // Three bytes from far away take more bits than they save.
    return found == 3 && *distance > 4096 ? 0 : found;
}

// `bytes` compressed into `room` bytes: their count, or 0 when they do not
// fit.
static size_t zip_deflate(const unsigned char *bytes, size_t length, unsigned char *to, size_t room) {
    ZipState *state = calloc(1, sizeof *state);
    if (state == NULL) {
        return 0;
    }
    for (int i = 3; i <= 258; i++) {
        state->length_codes[i] = (uint8_t)zip_length_code(i);
    }
    ZipOut out = {.bytes = to, .room = room};
    size_t at = 0;
    // Bytes since the last match: sound and pictures have few, and then
    // fewer places are tried.
    size_t alone = 0;
    while (at < length && !out.full) {
        if (state->count >= ZIP_TOKENS - 2) {
            zip_block(state, bytes, at, false, &out);
        }
        int distance = 0;
        size_t skip = alone >> 8 > 7 ? 7 : alone >> 8;
        int match = skip > 0 && at % (skip + 1) != 0 ? 0 : zip_match(state, bytes, length, at, 0, &distance);
        zip_remember(state, bytes, length, at);
        if (match == 0) {
            zip_token(state, bytes[at++], 0);
            alone++;
            continue;
        }
        alone = 0;
        if (match < 32) {
            int later = 0;
            int longer = zip_match(state, bytes, length, at + 1, match, &later);
            if (longer > match) {
                zip_token(state, bytes[at++], 0);
                zip_remember(state, bytes, length, at);
                match = longer;
                distance = later;
            }
        }
        zip_token(state, match, distance);
        for (int i = 1; i < match; i++) {
            zip_remember(state, bytes, length, at + (size_t)i);
        }
        at += (size_t)match;
    }
    zip_block(state, bytes, at, true, &out);
    zip_put(&out, 0, (8 - out.held % 8) % 8);
    free(state);
    return out.full ? 0 : out.length;
}

// ----- Taking out ------------------------------------------------------------

typedef struct {
    const unsigned char *bytes;
    size_t length;
    size_t at;
    uint64_t bits;
    int held;
    bool failed;
} ZipIn;

static void zip_fill(ZipIn *in) {
    while (in->held <= 48 && in->at < in->length) {
        in->bits |= (uint64_t)in->bytes[in->at++] << in->held;
        in->held += 8;
    }
}

static uint32_t zip_take(ZipIn *in, int count) {
    zip_fill(in);
    if (in->held < count) {
        in->failed = true;
        return 0;
    }
    uint32_t value = (uint32_t)(in->bits & (((uint64_t)1 << count) - 1));
    in->bits >>= count;
    in->held -= count;
    return value;
}

#define ZIP_QUICK 10

typedef struct {
    // By the next ten bits: the symbol times 16 plus its code's length, or 0
    // for a longer code.
    uint16_t quick[1 << ZIP_QUICK];
    uint16_t of_length[16];
    uint16_t symbols[ZIP_CODES];
} ZipCode;

// Whether the lengths make a code: no more codes than their bits allow.
static bool zip_read_code(ZipCode *code, const uint8_t *lengths, int symbols) {
    memset(code, 0, sizeof *code);
    for (int i = 0; i < symbols; i++) {
        code->of_length[lengths[i]]++;
    }
    code->of_length[0] = 0;
    int left = 1;
    uint16_t starts[16] = {0};
    for (int i = 1; i < 16; i++) {
        left = left * 2 - code->of_length[i];
        if (left < 0) {
            return false;
        }
        starts[i] = (uint16_t)(starts[i - 1] + code->of_length[i - 1]);
    }
    uint16_t codes[ZIP_CODES];
    zip_codes(lengths, symbols, codes);
    for (int i = 0; i < symbols; i++) {
        if (lengths[i] == 0) {
            continue;
        }
        code->symbols[starts[lengths[i]]++] = (uint16_t)i;
        if (lengths[i] <= ZIP_QUICK) {
            for (int at = codes[i]; at < 1 << ZIP_QUICK; at += 1 << lengths[i]) {
                code->quick[at] = (uint16_t)(i << 4 | lengths[i]);
            }
        }
    }
    return true;
}

static int zip_symbol(ZipIn *in, const ZipCode *code) {
    zip_fill(in);
    uint16_t quick = code->quick[in->bits & ((1 << ZIP_QUICK) - 1)];
    if (quick != 0 && (quick & 15) <= in->held) {
        in->bits >>= quick & 15;
        in->held -= quick & 15;
        return quick >> 4;
    }
    int value = 0;
    int first = 0;
    int index = 0;
    for (int length = 1; length < 16 && length <= in->held; length++) {
        value |= (int)(in->bits >> (length - 1)) & 1;
        int count = code->of_length[length];
        if (value - first < count) {
            in->bits >>= length;
            in->held -= length;
            return code->symbols[index + value - first];
        }
        index += count;
        first = (first + count) << 1;
        value <<= 1;
    }
    in->failed = true;
    return 0;
}

// Whether `length` compressed bytes give exactly `size` bytes at `to`.
static bool zip_inflate(const unsigned char *bytes, size_t length, unsigned char *to, size_t size) {
    ZipIn in = {.bytes = bytes, .length = length};
    ZipCode codes;
    ZipCode distances;
    size_t made = 0;
    bool final = false;
    while (!final) {
        final = zip_take(&in, 1) == 1;
        uint32_t kind = zip_take(&in, 2);
        if (in.failed || kind == 3) {
            return false;
        }
        if (kind == 0) {
            zip_take(&in, in.held % 8);
            uint32_t piece = zip_take(&in, 16);
            uint32_t check = zip_take(&in, 16);
            if (in.failed || (piece ^ 0xFFFF) != check || piece > size - made) {
                return false;
            }
            // The bytes read ahead go back.
            in.at -= (size_t)(in.held / 8);
            in.bits = 0;
            in.held = 0;
            if (piece > in.length - in.at) {
                return false;
            }
            memcpy(to + made, in.bytes + in.at, piece);
            in.at += piece;
            made += piece;
            continue;
        }
        uint8_t lengths[ZIP_CODES + 32] = {0};
        if (kind == 1) {
            uint8_t fixed_distances[ZIP_DISTANCES];
            zip_fixed_lengths(lengths, fixed_distances);
            zip_read_code(&codes, lengths, ZIP_CODES);
            zip_read_code(&distances, fixed_distances, ZIP_DISTANCES);
        } else {
            int code_count = (int)zip_take(&in, 5) + 257;
            int distance_count = (int)zip_take(&in, 5) + 1;
            int order_count = (int)zip_take(&in, 4) + 4;
            if (in.failed || code_count > 286 || distance_count > ZIP_DISTANCES) {
                return false;
            }
            uint8_t run_lengths[19] = {0};
            for (int i = 0; i < order_count; i++) {
                run_lengths[zip_order[i]] = (uint8_t)zip_take(&in, 3);
            }
            if (in.failed || !zip_read_code(&codes, run_lengths, 19)) {
                return false;
            }
            int total = code_count + distance_count;
            for (int at = 0; at < total;) {
                int symbol = zip_symbol(&in, &codes);
                int times = 1;
                int value = symbol;
                if (symbol == 16) {
                    if (at == 0) {
                        return false;
                    }
                    value = lengths[at - 1];
                    times = 3 + (int)zip_take(&in, 2);
                } else if (symbol >= 17) {
                    value = 0;
                    times = symbol == 17 ? 3 + (int)zip_take(&in, 3) : 11 + (int)zip_take(&in, 7);
                }
                if (in.failed || times > total - at) {
                    return false;
                }
                while (times-- > 0) {
                    lengths[at++] = (uint8_t)value;
                }
            }
            if (!zip_read_code(&distances, lengths + code_count, distance_count) ||
                !zip_read_code(&codes, lengths, code_count)) {
                return false;
            }
        }
        while (true) {
            int symbol = zip_symbol(&in, &codes);
            if (in.failed) {
                return false;
            }
            if (symbol < 256) {
                if (made == size) {
                    return false;
                }
                to[made++] = (unsigned char)symbol;
                continue;
            }
            if (symbol == 256) {
                break;
            }
            if (symbol > 285) {
                return false;
            }
            size_t count = zip_length_base[symbol - 257] + zip_take(&in, zip_length_extra[symbol - 257]);
            int code = zip_symbol(&in, &distances);
            if (in.failed || code >= ZIP_DISTANCES) {
                return false;
            }
            size_t distance = zip_distance_base[code] + zip_take(&in, zip_distance_extra[code]);
            if (in.failed || distance > made || count > size - made) {
                return false;
            }
            for (size_t i = 0; i < count; i++) {
                to[made + i] = to[made + i - distance];
            }
            made += count;
        }
    }
    return made == size;
}

// ----- The archive's parts ---------------------------------------------------

static void zip_little(unsigned char *to, uint32_t value, int size) {
    for (int i = 0; i < size; i++) {
        to[i] = (unsigned char)(value >> (8 * i));
    }
}

static uint32_t zip_number(const unsigned char *from, int size) {
    uint32_t value = 0;
    for (int i = 0; i < size; i++) {
        value |= (uint32_t)from[i] << (8 * i);
    }
    return value;
}

static String *zip_bytes(size_t length) {
    String *made = destrier_allocate((int64_t)sizeof(String) + (int64_t)length + 1, NULL);
    made->length = (int64_t)length;
    made->bytes[length] = '\0';
    return made;
}

// "e" and why an archive cannot be read.
static String *zip_failure(const char *message) {
    String *answer = zip_bytes(strlen(message) + 1);
    answer->bytes[0] = 'e';
    memcpy(answer->bytes + 1, message, strlen(message));
    return answer;
}

// A file's header and bytes, as they stand in an archive. Its date is the
// first the format knows, so the same files always make the same archive.
static String *zip_entry(const char *name, size_t name_length, bool compress, const unsigned char *bytes,
                         size_t length) {
    size_t head = 30 + name_length;
    unsigned char *smaller = compress && length > 0 ? malloc(length) : NULL;
    size_t packed = smaller == NULL ? 0 : zip_deflate(bytes, length, smaller, length - 1);
    size_t kept = packed > 0 ? packed : length;
    String *entry = zip_bytes(head + kept);
    unsigned char *to = (unsigned char *)entry->bytes;
    memcpy(to, "PK\x03\x04", 4);
    zip_little(to + 4, 20, 2);
    zip_little(to + 6, 0x0800, 2); // the name is UTF-8
    zip_little(to + 8, packed > 0 ? 8 : 0, 2);
    zip_little(to + 10, 0, 2);
    zip_little(to + 12, 33, 2); // 1980-01-01
    zip_little(to + 14, zip_crc(bytes, length), 4);
    zip_little(to + 18, (uint32_t)kept, 4);
    zip_little(to + 22, (uint32_t)length, 4);
    zip_little(to + 26, (uint32_t)name_length, 2);
    zip_little(to + 28, 0, 2);
    memcpy(to + 30, name, name_length);
    if (kept > 0) {
        memcpy(to + head, packed > 0 ? smaller : bytes, kept);
    }
    free(smaller);
    return entry;
}

// The files of an archive, from the list at its end: "o", then for each the
// 20 bytes start, kept size, size, CRC-32, method (2) and the name's length
// (2), and the name. Folders are left out.
static String *zip_list(const unsigned char *bytes, size_t length) {
    const char *damaged = "the ZIP file is damaged";
    if (length < 22) {
        return zip_failure("not a ZIP file");
    }
    // The end record is last, before a comment of 65,535 bytes at most.
    size_t end = length - 22;
    size_t lowest = end > 65535 ? end - 65535 : 0;
    while (memcmp(bytes + end, "PK\x05\x06", 4) != 0 || end + 22 + zip_number(bytes + end + 20, 2) > length) {
        if (end == lowest) {
            return zip_failure("not a ZIP file");
        }
        end--;
    }
    uint32_t count = zip_number(bytes + end + 10, 2);
    size_t size = zip_number(bytes + end + 12, 4);
    size_t start = zip_number(bytes + end + 16, 4);
    if (count == 0xFFFF || size == 0xFFFFFFFFu || start == 0xFFFFFFFFu) {
        return zip_failure("ZIP files over 4 GB or 65,534 files (ZIP64) cannot be read");
    }
    if (size > end || start > end - size) {
        return zip_failure(damaged);
    }
    // Bytes before the archive (a program that unpacks itself) move it all.
    size_t moved = end - size - start;
    size_t room = 1;
    size_t at = start + moved;
    for (int pass = 0; pass < 2; pass++) {
        String *answer = pass == 1 ? zip_bytes(room) : NULL;
        unsigned char *to = NULL;
        if (answer != NULL) {
            answer->bytes[0] = 'o';
            to = (unsigned char *)answer->bytes + 1;
        }
        at = start + moved;
        for (uint32_t i = 0; i < count; i++) {
            if (at + 46 > end || memcmp(bytes + at, "PK\x01\x02", 4) != 0) {
                return zip_failure(damaged);
            }
            const unsigned char *entry = bytes + at;
            size_t name_length = zip_number(entry + 28, 2);
            size_t kept = zip_number(entry + 20, 4);
            size_t whole = zip_number(entry + 24, 4);
            size_t local = zip_number(entry + 42, 4);
            at += 46 + name_length + zip_number(entry + 30, 2) + zip_number(entry + 32, 2);
            if (at > end) {
                return zip_failure(damaged);
            }
            if (name_length > 0 && entry[46 + name_length - 1] == '/') {
                continue;
            }
            if (kept == 0xFFFFFFFFu || whole == 0xFFFFFFFFu || local == 0xFFFFFFFFu) {
                return zip_failure("ZIP files over 4 GB or 65,534 files (ZIP64) cannot be read");
            }
            if (zip_number(entry + 8, 2) & 1) {
                return zip_failure("ZIP files with a password cannot be read");
            }
            local += moved;
            if (local + 30 > end || memcmp(bytes + local, "PK\x03\x04", 4) != 0) {
                return zip_failure(damaged);
            }
            size_t from = local + 30 + zip_number(bytes + local + 26, 2) + zip_number(bytes + local + 28, 2);
            if (from > end || kept > end - from) {
                return zip_failure(damaged);
            }
            if (to == NULL) {
                room += 20 + name_length;
                continue;
            }
            zip_little(to, (uint32_t)from, 4);
            zip_little(to + 4, (uint32_t)kept, 4);
            zip_little(to + 8, (uint32_t)whole, 4);
            memcpy(to + 12, entry + 16, 4);
            memcpy(to + 16, entry + 10, 2);
            zip_little(to + 18, (uint32_t)name_length, 2);
            memcpy(to + 20, entry + 46, name_length);
            to += 20 + name_length;
        }
        if (answer != NULL) {
            return answer;
        }
    }
    return zip_failure(damaged);
}

// A file's bytes as an archive keeps them, made whole again: "o" and the
// file's own bytes, checked against its CRC-32.
static String *zip_whole(const unsigned char *bytes, size_t length, int method, size_t size, uint32_t crc) {
    if (method != 0 && method != 8) {
        return zip_failure("the ZIP file uses a compression other than DEFLATE");
    }
    // DEFLATE makes a byte into 1,032 at most: a file said to be larger
    // than that is not given the memory.
    if (method == 0 ? size != length : size / 1032 > length) {
        return zip_failure("the ZIP file is damaged");
    }
    String *answer = zip_bytes(size + 1);
    unsigned char *to = (unsigned char *)answer->bytes + 1;
    answer->bytes[0] = 'o';
    bool whole = true;
    if (method == 8) {
        whole = zip_inflate(bytes, length, to, size);
    } else if (size > 0) {
        memcpy(to, bytes, size);
    }
    if (!whole || zip_crc(to, size) != crc) {
        destrier_release(answer);
        return zip_failure("the ZIP file is damaged");
    }
    return answer;
}

// `bytes` as gzip has them: a header, DEFLATE, the CRC-32 and the size.
static String *zip_gzip(const unsigned char *bytes, size_t length) {
    // What does not get smaller is stored, five bytes more for each 64 KB.
    size_t room = length + length / 65535 * 5 + 64;
    unsigned char *packed = malloc(room);
    size_t size = packed == NULL ? 0 : zip_deflate(bytes, length, packed, room);
    if (size == 0) {
        free(packed);
        raise_panic(copy_text("gzip: out of memory"));
    }
    String *made = zip_bytes(18 + size);
    unsigned char *to = (unsigned char *)made->bytes;
    memcpy(to, "\x1f\x8b\x08\0\0\0\0\0\0\xff", 10);
    memcpy(to + 10, packed, size);
    zip_little(to + 10 + size, zip_crc(bytes, length), 4);
    zip_little(to + 14 + size, (uint32_t)length, 4);
    free(packed);
    return made;
}

// What gzip packed: "o" and the bytes, or "e" and why not.
static String *zip_gunzip(const unsigned char *bytes, size_t length) {
    static const char damaged[] = "the gzip data is damaged";
    if (length < 18 || bytes[0] != 0x1f || bytes[1] != 0x8b) {
        return zip_failure("this is not gzip data");
    }
    int flags = bytes[3];
    size_t at = 10;
    if (flags & 4) {
        at += 2 + zip_number(bytes + 10, 2);
    }
    // The file's name, then a comment.
    for (int flag = 8; flag <= 16; flag *= 2) {
        if (flags & flag) {
            while (at < length && bytes[at] != 0) {
                at++;
            }
            at++;
        }
    }
    at += flags & 2 ? 2 : 0;
    if (bytes[2] != 8 || at + 8 > length) {
        return zip_failure(damaged);
    }
    size_t packed = length - 8 - at;
    size_t size = zip_number(bytes + length - 4, 4);
    if (size / 1032 > packed) {
        return zip_failure(damaged);
    }
    String *answer = zip_bytes(size + 1);
    unsigned char *to = (unsigned char *)answer->bytes + 1;
    answer->bytes[0] = 'o';
    if (!zip_inflate(bytes + at, packed, to, size) ||
        zip_crc(to, size) != zip_number(bytes + length - 8, 4)) {
        destrier_release(answer);
        return zip_failure(damaged);
    }
    return answer;
}

// The `zip` module's one call. `request` is "gzip", "gunzip", "crc" (4 bytes, the most
// significant first), "store <name>" or "deflate <name>" (a file's entry),
// "list" (an archive's files) or "whole <method> <size> <crc>".
String *destrier_zip_run(String *request, String *data) {
    const unsigned char *bytes = (const unsigned char *)data->bytes;
    size_t length = (size_t)data->length;
    if (strcmp(request->bytes, "crc") == 0) {
        uint32_t crc = zip_crc(bytes, length);
        String *answer = zip_bytes(4);
        for (int i = 0; i < 4; i++) {
            answer->bytes[i] = (char)(crc >> (24 - 8 * i));
        }
        return answer;
    }
    if (strcmp(request->bytes, "gzip") == 0) {
        return zip_gzip(bytes, length);
    }
    if (strcmp(request->bytes, "gunzip") == 0) {
        return zip_gunzip(bytes, length);
    }
    if (strcmp(request->bytes, "list") == 0) {
        return zip_list(bytes, length);
    }
    if (strncmp(request->bytes, "whole ", 6) == 0) {
        char *rest = NULL;
        int method = (int)strtoul(request->bytes + 6, &rest, 10);
        size_t size = (size_t)strtoull(rest, &rest, 10);
        uint32_t crc = (uint32_t)strtoull(rest, &rest, 10);
        return zip_whole(bytes, length, method, size, crc);
    }
    bool compress = request->bytes[0] == 'd';
    size_t skipped = compress ? 8 : 6;
    return zip_entry(request->bytes + skipped, (size_t)request->length - skipped, compress, bytes, length);
}
