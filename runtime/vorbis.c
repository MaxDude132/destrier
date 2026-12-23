// Ogg Vorbis files from samples, for `encode` in the `sound` module.
// Included by sound.c after mp3.c, with which it shares what is known of the
// ear.
//
// A Vorbis file brings its own tables, so this encoder makes them for each
// sound rather than carry ones made for all: it works out every number the
// file holds, counts them, and gives the most common ones the shortest
// codes.
//
// - The sound is cut into blocks that overlap by half: long ones, and
//   shorter ones where a sound starts suddenly (`vorbis_cut`). A cosine
//   transform turns each into lines.
// - Each block has a floor for each channel: the step its lines are rounded
//   to, drawn as straight segments between a few points, from the noise the
//   ear misses there (`vorbis_mask`, `vorbis_floor`).
// - The lines, divided by the floor and rounded, are written 32 at a time,
//   with the table that suits their size (`vorbis_kind`).
// - All floors go up or down together so that the file has the bitrate asked
//   for (`sound_vorbis`): it is an average, and quiet parts take less.

#define VORBIS_LARGEST 2137  // the largest number the tables write
#define VORBIS_KINDS 12      // of groups of lines, by their size
#define VORBIS_POINTS 48     // the most points of a floor
#define VORBIS_LEVELS 128    // the heights a floor's point can have
#define VORBIS_WORD 2        // groups whose kinds are written together

// Bits written from the lowest up, as Vorbis has them.
typedef struct VorbisBits {
    SoundBits out;
    uint64_t held;
    int count;
} VorbisBits;

static void vorbis_bits(VorbisBits *bits, uint32_t value, int count) {
    bits->held |= (uint64_t)value << bits->count;
    bits->count += count;
    while (bits->count >= 8) {
        sound_bits(&bits->out, (uint32_t)bits->held & 0xFF, 8);
        bits->held >>= 8;
        bits->count -= 8;
    }
}

static void vorbis_bits_end(VorbisBits *bits) {
    if (bits->count > 0) {
        vorbis_bits(bits, 0, 8 - bits->count);
    }
}

// A table: `size` numbers each way from 0, `together` at a time, times
// `step`; or, with `step` 0, numbers from 0 on, which mean something else
// than lines.
typedef struct VorbisBook {
    int together, size, step, entries;
    uint32_t *counts;
    uint8_t *lengths;
    uint32_t *codes;
} VorbisBook;

// The tables of each kind of group: up to three, each taking what the one
// before left. Kind 0 is all zeros. The kinds of the same size differ in how
// many of the numbers are 0.
static const struct {
    int books[3];
} vorbis_kinds[VORBIS_KINDS] = {
    {{-1, -1, -1}}, {{0, -1, -1}}, {{1, -1, -1}},  {{2, -1, -1}},
    {{3, -1, -1}},  {{4, -1, -1}}, {{5, -1, -1}},  {{6, -1, -1}},
    {{7, -1, -1}},  {{8, -1, -1}}, {{9, 10, -1}}, {{11, 12, 13}},
};
#define VORBIS_LINE_BOOKS 14
static const int vorbis_shapes[VORBIS_LINE_BOOKS][3] = {
    {4, 1, 1}, {4, 1, 1}, {4, 1, 1},  {4, 1, 1}, {4, 2, 1},   {2, 2, 1},  {2, 4, 1},
    {2, 7, 1}, {2, 15, 1}, {1, 7, 15}, {2, 7, 1}, {1, 9, 225}, {1, 7, 15}, {2, 7, 1},
};
// After them: the floors' heights and the groups' kinds, of short blocks and
// of long ones.
#define VORBIS_FLOOR_BOOK 14
#define VORBIS_KIND_BOOK 16
#define VORBIS_BOOKS 18
// A table's place in the file, where those of the lines come last: Chrome's
// decoder (Symphonia) refuses a file whose first table is for lines.
#define VORBIS_PLACE(book) (((book) + VORBIS_BOOKS - VORBIS_LINE_BOOKS) % VORBIS_BOOKS)

// A size of block: `lines` lines from twice as many samples.
typedef struct VorbisSize {
    int lines;
    float *window;           // the rising half
    float *turns;            // for the transform: cosines and sines
    float *circle;           // and of its inner one
    int group;               // the lines of a group
    int groups;              // those that are written
    // The floor's points: from left to right, then in the order written.
    int bands;               // points but the first and last
    int edges[VORBIS_POINTS + 1];
    int places[VORBIS_POINTS + 2];
    int order[VORBIS_POINTS + 2];
    int below[VORBIS_POINTS + 2], above[VORBIS_POINTS + 2];
    float quiet[VORBIS_POINTS];
    float spread[VORBIS_POINTS][VORBIS_POINTS];
    float strength[VORBIS_POINTS][2];
} VorbisSize;

typedef struct VorbisBlock {
    bool is_long;
    int64_t middle;  // the sample its middle is on
    size_t at;       // its lines, from the start of each channel's
} VorbisBlock;

typedef struct Vorbis {
    int channels, rate;
    VorbisSize sizes[2];
    VorbisBook books[VORBIS_BOOKS];
    float heights[256];
    VorbisBlock *blocks;
    size_t count;
    size_t lines;       // of each channel
    float *values;      // every block's lines, channel after channel
    float *masks;       // the noise allowed at each point, in heights
    // Two channels are written together, as the larger of each pair of
    // numbers and how far the other is from it, when that is shorter for
    // the whole sound: `apart` and `together` are the bits of each, about.
    bool joined;
    double apart, together;
    // What the file holds: the floors' heights (as written), and the lines
    // rounded.
    bool *silent;
    uint8_t *points;
    int16_t *numbers;
    float *work;
} Vorbis;

static void *vorbis_room(size_t count, size_t size) {
    void *made = calloc(count > 0 ? count : 1, size);
    if (made == NULL) {
        out_of_memory();
    }
    return made;
}

// ----- The transform --------------------------------------------------------------------

// A discrete Fourier transform, in place, of `count` pairs (a power of two).
static void vorbis_fourier(float *pairs, int count, const float *circle) {
    for (int index = 1, turned = 0; index < count; index++) {
        int bit = count >> 1;
        for (; turned & bit; bit >>= 1) {
            turned ^= bit;
        }
        turned ^= bit;
        if (index < turned) {
            for (int part = 0; part < 2; part++) {
                float held = pairs[2 * index + part];
                pairs[2 * index + part] = pairs[2 * turned + part];
                pairs[2 * turned + part] = held;
            }
        }
    }
    for (int half = 1; half < count; half *= 2) {
        int stride = count / (2 * half);
        for (int start = 0; start < count; start += 2 * half) {
            for (int index = 0; index < half; index++) {
                float real = circle[2 * index * stride], imaginary = circle[2 * index * stride + 1];
                float *one = pairs + 2 * (start + index), *two = one + 2 * half;
                float x = two[0] * real - two[1] * imaginary;
                float y = two[0] * imaginary + two[1] * real;
                two[0] = one[0] - x;
                two[1] = one[1] - y;
                one[0] += x;
                one[1] += y;
            }
        }
    }
}

// The lines of `samples` (twice as many, already windowed).
static void vorbis_transform(const VorbisSize *size, const float *samples, float *lines,
                             float *work) {
    int count = size->lines, half = count / 2;
    // Folded in two, then a cosine transform of that.
    for (int index = 0; index < half; index++) {
        work[index] = -samples[3 * half - 1 - index] - samples[3 * half + index];
        work[half + index] = samples[index] - samples[count - 1 - index];
    }
    float *pairs = work + count;
    for (int index = 0; index < half; index++) {
        float one = work[2 * index], two = work[count - 1 - 2 * index];
        float real = size->turns[2 * index], imaginary = size->turns[2 * index + 1];
        pairs[2 * index] = one * real - two * imaginary;
        pairs[2 * index + 1] = one * imaginary + two * real;
    }
    vorbis_fourier(pairs, half, size->circle);
    float scale = 2.0f / (float)count;
    for (int index = 0; index < half; index++) {
        float one = pairs[2 * index], two = pairs[2 * index + 1];
        float real = size->turns[2 * index], imaginary = size->turns[2 * index + 1];
        lines[2 * index] = (one * real - two * imaginary) * scale;
        lines[count - 1 - 2 * index] = -(one * imaginary + two * real) * scale;
    }
}

static void vorbis_set_size(Vorbis *vorbis, VorbisSize *size, int lines, int group, double highest) {
    const double pi = 3.14159265358979323846;
    size->lines = lines;
    size->window = vorbis_room((size_t)lines, sizeof(float));
    size->turns = vorbis_room((size_t)lines, sizeof(float));
    size->circle = vorbis_room((size_t)lines, sizeof(float));
    for (int index = 0; index < lines; index++) {
        double wave = sin(pi / 2.0 * (index + 0.5) / lines);
        size->window[index] = (float)sin(pi / 2.0 * wave * wave);
    }
    for (int index = 0; index < lines / 2; index++) {
        double turn = -pi * (4 * index + 1) / (4.0 * lines);
        size->turns[2 * index] = (float)cos(turn);
        size->turns[2 * index + 1] = (float)sin(turn);
        double part = -2.0 * pi * index / (lines / 2);
        size->circle[2 * index] = (float)cos(part);
        size->circle[2 * index + 1] = (float)sin(part);
    }
    double hertz = vorbis->rate / 2.0 / lines;
    size->group = group;
    size->groups = (int)ceil(fmin(highest / hertz, lines) / group);
    // Bands of half a bark, four lines at least.
    int from = 0;
    size->bands = 0;
    double middles[VORBIS_POINTS];
    while (from < lines) {
        int to = from + 4;
        while (to < lines && sound_bark(to * hertz) - sound_bark(from * hertz) < 0.55) {
            to++;
        }
        if (lines - to < 4 || size->bands == VORBIS_POINTS - 1) {
            to = lines;
        }
        double quiet = 1.0;
        for (int line = from; line < to; line++) {
            quiet = fmin(quiet, sound_quiet((line + 0.5) * hertz));
        }
        int band = size->bands++;
        size->edges[band] = from;
        size->quiet[band] = (float)quiet;
        middles[band] = sound_bark((from + to) / 2.0 * hertz);
        size->places[band + 1] = (from + to) / 2;
        double hiss = fmax(18.0 - 0.6 * middles[band], 5.0);
        double tone = 26.0 - 0.4 * middles[band];
        size->strength[band][0] = (float)pow(10.0, -hiss / 10.0);
        size->strength[band][1] = (float)pow(10.0, -tone / 10.0);
        from = to;
    }
    size->edges[size->bands] = lines;
    size->places[0] = 0;
    size->places[size->bands + 1] = lines;
    for (int one = 0; one < size->bands; one++) {
        for (int two = 0; two < size->bands; two++) {
            double away = middles[two] - middles[one];
            double decibels = one == two ? 0.0 : away < 0 ? 27.0 * away : -12.0 * away - 3.0;
            size->spread[one][two] = (float)pow(10.0, decibels / 10.0);
        }
    }
    // The points are written from the coarsest, each guessed from its
    // neighbours among those before it.
    int written = 2;
    size->order[0] = 0;
    size->order[1] = size->bands + 1;
    bool known[VORBIS_POINTS + 2] = {false};
    known[0] = known[size->bands + 1] = true;
    while (written < size->bands + 2) {
        // The middle of each gap in turn.
        bool before[VORBIS_POINTS + 2];
        memcpy(before, known, sizeof before);
        int left = 0;
        for (int point = 1; point < size->bands + 2; point++) {
            if (!before[point]) {
                continue;
            }
            if (point - left > 1) {
                int middle = (point + left) / 2;
                known[middle] = true;
                size->below[written] = left;
                size->above[written] = point;
                size->order[written++] = middle;
            }
            left = point;
        }
    }
}

// ----- Blocks ---------------------------------------------------------------------------

static float vorbis_sample(const Vorbis *vorbis, const double *samples, int64_t total, int channel,
                           int64_t frame) {
    if (frame < 0 || frame >= total) {
        return 0.0f;
    }
    double sample = samples[frame * vorbis->channels + channel];
    return sample > 1.0 ? 1.0f : sample < -1.0 ? -1.0f : sample == sample ? (float)sample : 0.0f;
}

// Lists the blocks: the middle of the first is the first sample, and that of
// the last is past the end.
static void vorbis_cut(Vorbis *vorbis, const double *samples, int64_t total) {
    int lines = vorbis->sizes[1].lines, small = vorbis->sizes[0].lines;
    size_t slots = (size_t)((total + lines - 1) / lines) + 1;
    bool *sudden = vorbis_room(slots + 1, sizeof *sudden);
    for (int channel = 0; channel < vorbis->channels; channel++) {
        float loudness[3] = {0}, last = 0, one = 0;
        for (int64_t from = 0; from < total; from += small) {
            float energy = 0;
            for (int index = 0; index < small; index++) {
                // Differences: low sounds count for little.
                float sample = vorbis_sample(vorbis, samples, total, channel, from + index);
                float change = sample - 2 * last + one;
                one = last;
                last = sample;
                energy += change * change;
            }
            energy /= (float)small;
            float loudest = fmaxf(loudness[0], fmaxf(loudness[1], loudness[2]));
            size_t slot = (size_t)((from + lines / 2) / lines);
            // The first two blocks are long: nothing is heard before the
            // middle of the first, and stb_vorbis loses its end when the
            // next is short.
            if (energy > 1e-6f && energy > 10.0f * loudest && slot > 1) {
                sudden[slot] = true;
            }
            loudness[0] = loudness[1];
            loudness[1] = loudness[2];
            loudness[2] = energy;
        }
    }
    int parts = lines / small;
    vorbis->blocks = vorbis_room(slots * (size_t)parts, sizeof *vorbis->blocks);
    for (size_t slot = 0; slot < slots; slot++) {
        int64_t middle = (int64_t)slot * lines;
        for (int part = 0; part < (sudden[slot] ? parts : 1); part++) {
            vorbis->blocks[vorbis->count++] = (VorbisBlock){
                .is_long = !sudden[slot],
                .middle = sudden[slot] ? middle - lines / 2 + small / 2 + part * small : middle,
                .at = slot * (size_t)lines + (size_t)(part * small),
            };
        }
    }
    // Nothing after the block in which the sound ends: decoders cut only
    // the last one short.
    size_t needed = 0;
    while (needed + 1 < vorbis->count && vorbis->blocks[needed].middle < total) {
        needed++;
    }
    vorbis->count = needed + 1;
    vorbis->lines = slots * (size_t)lines;
    free(sudden);
}

// The lines of `block`, whose neighbours tell how its window ends, from the
// samples' channel `from`.
static void vorbis_read(Vorbis *vorbis, const double *samples, int64_t total, size_t block,
                        int channel, int from) {
    const VorbisBlock *is = &vorbis->blocks[block];
    const VorbisSize *size = &vorbis->sizes[is->is_long];
    int lines = size->lines;
    float *cut = vorbis->work;
    for (int index = 0; index < 2 * lines; index++) {
        cut[index] = vorbis_sample(vorbis, samples, total, from, is->middle - lines + index);
    }
    for (int side = 0; side < 2; side++) {
        bool near_long = side == 0 ? block == 0 || vorbis->blocks[block - 1].is_long
                                   : block + 1 >= vorbis->count || vorbis->blocks[block + 1].is_long;
        const VorbisSize *edge = &vorbis->sizes[is->is_long && near_long];
        int quiet = (lines - edge->lines) / 2;
        for (int index = 0; index < lines; index++) {
            float *sample = side == 0 ? &cut[index] : &cut[2 * lines - 1 - index];
            if (index < quiet) {
                *sample = 0;
            } else if (index < quiet + edge->lines) {
                *sample *= edge->window[index - quiet];
            }
        }
    }
    vorbis_transform(size, cut, vorbis->values + (size_t)channel * vorbis->lines + is->at,
                     cut + 2 * lines);
}

// A step as a height of a floor, whole or not.
static float vorbis_height(float step) {
    // The heights go up by 6.5 % each, to 1 for the last.
    return 255.0f + logf(step) / 0.06296125f;
}

// The noise the ear misses at each point of a floor.
static void vorbis_mask(Vorbis *vorbis, size_t block, int channel) {
    const VorbisBlock *is = &vorbis->blocks[block];
    const VorbisSize *size = &vorbis->sizes[is->is_long];
    const float *lines = vorbis->values + (size_t)channel * vorbis->lines + is->at;
    float hiding[VORBIS_POINTS];
    for (int band = 0; band < size->bands; band++) {
        float energy = 0, sum = 0;
        int width = size->edges[band + 1] - size->edges[band];
        for (int line = size->edges[band]; line < size->edges[band + 1]; line++) {
            energy += lines[line] * lines[line];
            sum += fabsf(lines[line]);
        }
        float even = energy > 0 ? sum / sqrtf(energy * (float)width) : 1.0f;
        float tone = fminf(fmaxf((0.75f - even) / 0.35f, 0.0f), 1.0f);
        hiding[band] = energy / (float)width * (size->strength[band][1] * tone +
                                                size->strength[band][0] * (1.0f - tone));
    }
    float *masks = vorbis->masks + (block * (size_t)vorbis->channels + (size_t)channel) * 2 * VORBIS_POINTS;
    for (int band = 0; band < size->bands; band++) {
        float most = 1e-12f;
        for (int from = 0; from < size->bands; from++) {
            most = fmaxf(most, hiding[from] * size->spread[from][band]);
        }
        // Rounding to a step makes a noise of a twelfth of its square.
        masks[band] = vorbis_height(sqrtf(12.0f * most));
        // The largest line near must stay a number that the tables write.
        float peak = 1e-12f;
        int first = size->edges[band > 0 ? band - 1 : 0];
        int end = size->edges[band + 1 < size->bands ? band + 2 : size->bands];
        for (int line = first; line < end; line++) {
            peak = fmaxf(peak, fabsf(lines[line]));
        }
        masks[VORBIS_POINTS + band] = vorbis_height(peak / 900.0f);
    }
}

// ----- Floors ---------------------------------------------------------------------------

static int vorbis_between(int x0, int y0, int x1, int y1, int x) {
    int away = abs(y1 - y0) * (x - x0) / (x1 - x0);
    return y1 < y0 ? y0 - away : y0 + away;
}

// The floor of a block, `louder` heights over what the ear misses: its
// points as they are written go to `points`, its steps to `steps`.
static void vorbis_floor(const Vorbis *vorbis, const VorbisSize *size, const float *masks,
                         float louder, uint8_t *points, float *steps) {
    int heights[VORBIS_POINTS + 2];
    for (int band = 0; band < size->bands; band++) {
        float quiet = vorbis_height(sqrtf(12.0f * size->quiet[band]));
        float height = fmaxf(fmaxf(masks[band], quiet) + louder, masks[VORBIS_POINTS + band]);
        int level = (int)lrintf(height / 2.0f);
        heights[band + 1] = level < 0 ? 0 : level > VORBIS_LEVELS - 1 ? VORBIS_LEVELS - 1 : level;
    }
    heights[0] = heights[1];
    heights[size->bands + 1] = heights[size->bands];
    bool used[VORBIS_POINTS + 2] = {false};
    used[0] = used[size->bands + 1] = true;
    points[0] = (uint8_t)heights[0];
    points[1] = (uint8_t)heights[size->bands + 1];
    for (int index = 2; index < size->bands + 2; index++) {
        int point = size->order[index], low = size->below[index], high = size->above[index];
        int guess = vorbis_between(size->places[low], heights[low], size->places[high],
                                   heights[high], size->places[point]);
        int away = heights[point] - guess;
        if (away >= -1 && away <= 1) {
            // Near enough: left out, which takes the least room.
            heights[point] = guess;
            points[index] = 0;
            continue;
        }
        used[point] = used[low] = used[high] = true;
        int over = VORBIS_LEVELS - guess, room = over < guess ? over : guess;
        points[index] = (uint8_t)(away < 0 ? (away < -room ? room - away - 1 : -2 * away - 1)
                                           : (away >= room ? away + room : 2 * away));
    }
    // Drawn as the decoder draws it.
    int left = 0;
    for (int point = 1; point < size->bands + 2; point++) {
        if (!used[point]) {
            continue;
        }
        int x0 = size->places[left], x1 = size->places[point];
        int y0 = heights[left] * 2, y1 = heights[point] * 2;
        for (int x = x0; x < x1; x++) {
            steps[x] = vorbis->heights[vorbis_between(x0, y0, x1, y1, x)];
        }
        left = point;
    }
}

// ----- Numbers --------------------------------------------------------------------------

// The kind of a group of lines, by its largest number and their sum.
static int vorbis_kind(const int16_t *numbers, int count) {
    int most = 0, sum = 0;
    for (int index = 0; index < count; index++) {
        int number = abs(numbers[index]);
        most = number > most ? number : most;
        sum += number;
    }
    // As if there were 32.
    sum = sum * 32 / count;
    if (most <= 1) {
        return most == 0 ? 0 : sum <= 2 ? 1 : sum <= 5 ? 2 : sum <= 11 ? 3 : 4;
    }
    if (most <= 2) {
        return sum <= 18 ? 5 : 6;
    }
    return most <= 4 ? 7 : most <= 7 ? 8 : most <= 15 ? 9 : most <= 112 ? 10 : 11;
}

// The entry of `book` for the next numbers, whose part it writes is taken
// off them.
static int vorbis_entry(const VorbisBook *book, int *numbers) {
    int entry = 0, scale = 1, side = 2 * book->size + 1;
    for (int index = 0; index < book->together; index++) {
        int number = numbers[index], half = book->step / 2;
        int part = number < 0 ? -((-number + half) / book->step) : (number + half) / book->step;
        numbers[index] -= part * book->step;
        entry += (part + book->size) * scale;
        scale *= side;
    }
    return entry;
}

static int64_t vorbis_put(VorbisBits *out, VorbisBook *book, int entry) {
    if (out == NULL) {
        book->counts[entry]++;
        return 0;
    }
    vorbis_bits(out, book->codes[entry], book->lengths[entry]);
    return book->lengths[entry];
}

// Rounds the lines of `block` to their floors.
static void vorbis_round(Vorbis *vorbis, size_t block, float louder) {
    const VorbisBlock *is = &vorbis->blocks[block];
    const VorbisSize *size = &vorbis->sizes[is->is_long];
    size_t channels = (size_t)vorbis->channels;
    int written = size->group * size->groups;
    written = written < size->lines ? written : size->lines;
    float *steps = vorbis->work;
    for (size_t channel = 0; channel < channels; channel++) {
        size_t place = block * channels + channel;
        const float *lines = vorbis->values + channel * vorbis->lines + is->at;
        int16_t *numbers = vorbis->numbers + channel * vorbis->lines + is->at;
        vorbis_floor(vorbis, size, vorbis->masks + place * 2 * VORBIS_POINTS, louder,
                     vorbis->points + place * (VORBIS_POINTS + 2), steps);
        bool silent = true;
        for (int line = 0; line < size->lines; line++) {
            int number = line < written ? (int)fminf(fabsf(lines[line]) / steps[line] + 0.42f, 1068.0f)
                                        : 0;
            silent = silent && number == 0;
            numbers[line] = (int16_t)(lines[line] < 0 ? -number : number);
        }
        vorbis->silent[place] = silent;
    }
    if (channels != 2) {
        return;
    }
    int16_t *left = vorbis->numbers + is->at, *right = left + vorbis->lines;
    for (int line = 0; line < written; line++) {
        int one = left[line], two = right[line];
        if ((one | two) == 0) {
            continue;
        }
        bool first = abs(one) > abs(two);
        int larger = first ? one : two;
        int angle = larger > 0 ? one - two : two - one;
        if (vorbis->joined) {
            left[line] = (int16_t)larger;
            right[line] = (int16_t)angle;
        } else {
            vorbis->apart += log2((1 + abs(one)) * (1 + abs(two)));
            vorbis->together += log2((1 + abs(larger)) * (1 + abs(angle)));
        }
    }
}

// Writes `block`, or without `out` counts what it writes in the tables.
// Gives the bits beside the tables' codes.
static int64_t vorbis_write(Vorbis *vorbis, size_t block, VorbisBits *out) {
    const VorbisBlock *is = &vorbis->blocks[block];
    const VorbisSize *size = &vorbis->sizes[is->is_long];
    size_t channels = (size_t)vorbis->channels;
    int64_t plain = is->is_long ? 4 : 2;
    if (out != NULL) {
        vorbis_bits(out, 0, 1);
        vorbis_bits(out, is->is_long, 1);
        if (is->is_long) {
            vorbis_bits(out, block == 0 || vorbis->blocks[block - 1].is_long, 1);
            vorbis_bits(out, block + 1 >= vorbis->count || vorbis->blocks[block + 1].is_long, 1);
        }
    }
    const int16_t *numbers[8];
    size_t heard = 0;
    for (size_t channel = 0; channel < channels; channel++) {
        size_t place = block * channels + channel;
        plain++;
        if (out != NULL) {
            vorbis_bits(out, !vorbis->silent[place], 1);
        }
        // (Of two channels together, both are written unless both are silent.)
        if (vorbis->silent[place] &&
            !(vorbis->joined && !vorbis->silent[place ^ 1])) {
            continue;
        }
        numbers[heard++] = vorbis->numbers + channel * vorbis->lines + is->at;
        if (vorbis->silent[place]) {
            continue;
        }
        const uint8_t *points = vorbis->points + place * (VORBIS_POINTS + 2);
        plain += 14;
        if (out != NULL) {
            vorbis_bits(out, points[0], 7);
            vorbis_bits(out, points[1], 7);
        }
        for (int point = 2; point < size->bands + 2; point++) {
            vorbis_put(out, &vorbis->books[VORBIS_FLOOR_BOOK + is->is_long], points[point]);
        }
    }
    // The kinds of two groups at a time, then their numbers; what the first
    // tables leave comes after every group.
    uint8_t kinds[8][64];
    for (size_t index = 0; index < heard; index++) {
        for (int group = 0; group < size->groups; group++) {
            kinds[index][group] =
                (uint8_t)vorbis_kind(numbers[index] + group * size->group, size->group);
        }
        kinds[index][size->groups] = 0;
    }
    for (int turn = 0; turn < 3; turn++) {
        for (int group = 0; group < size->groups; group++) {
            for (size_t index = 0; index < heard && turn == 0 && group % VORBIS_WORD == 0; index++) {
                vorbis_put(out, &vorbis->books[VORBIS_KIND_BOOK + is->is_long],
                           kinds[index][group] * VORBIS_KINDS + kinds[index][group + 1]);
            }
            for (size_t index = 0; index < heard; index++) {
                const int *books = vorbis_kinds[kinds[index][group]].books;
                if (books[turn] < 0) {
                    continue;
                }
                const int16_t *from = numbers[index] + group * size->group;
                VorbisBook *book = &vorbis->books[books[turn]];
                for (int line = 0; line < size->group; line += book->together) {
                    int left[4];
                    for (int part = 0; part < book->together; part++) {
                        left[part] = from[line + part];
                        for (int before = 0; before < turn; before++) {
                            VorbisBook alone = vorbis->books[books[before]];
                            alone.together = 1;
                            vorbis_entry(&alone, &left[part]);
                        }
                    }
                    vorbis_put(out, book, vorbis_entry(book, left));
                }
            }
        }
    }
    return plain;
}

// ----- Tables ---------------------------------------------------------------------------

// Gives each entry of `book` that is used a code, shorter for the common
// ones (Huffman's codes, of 24 bits at most).
static void vorbis_make_codes(VorbisBook *book) {
    int entries = book->entries;
    // Two entries at least: some decoders refuse a table of one.
    int used = 0;
    for (int entry = 0; entry < entries; entry++) {
        used += book->counts[entry] > 0;
    }
    for (int entry = 0; entry < entries && used < 2; entry++) {
        if (book->counts[entry] == 0) {
            book->counts[entry] = 1;
            used++;
        }
    }
    // A heap of trees, the rarest first.
    uint64_t *weights = vorbis_room((size_t)entries * 2, sizeof *weights);
    int *parents = vorbis_room((size_t)entries * 2, sizeof *parents);
    int *heap = vorbis_room((size_t)entries + 1, sizeof *heap);
    for (int shift = 0;; shift++) {
        int count = 0, next = entries, longest = 0;
#define VORBIS_BEFORE(one, two) (weights[one] < weights[two])
        for (int entry = 0; entry < entries; entry++) {
            if (book->counts[entry] == 0) {
                continue;
            }
            weights[entry] = ((uint64_t)book->counts[entry] >> shift) + 1;
            int at = ++count;
            while (at > 1 && VORBIS_BEFORE(entry, heap[at / 2])) {
                heap[at] = heap[at / 2];
                at /= 2;
            }
            heap[at] = entry;
        }
        while (count > 1) {
            int two[2];
            for (int side = 0; side < 2; side++) {
                two[side] = heap[1];
                int moved = heap[count--], at = 1;
                while (2 * at <= count) {
                    int child = 2 * at;
                    if (child < count && VORBIS_BEFORE(heap[child + 1], heap[child])) {
                        child++;
                    }
                    if (!VORBIS_BEFORE(heap[child], moved)) {
                        break;
                    }
                    heap[at] = heap[child];
                    at = child;
                }
                heap[at] = moved;
            }
            weights[next] = weights[two[0]] + weights[two[1]];
            parents[two[0]] = parents[two[1]] = next;
            int at = ++count;
            while (at > 1 && VORBIS_BEFORE(next, heap[at / 2])) {
                heap[at] = heap[at / 2];
                at /= 2;
            }
            heap[at] = next++;
        }
#undef VORBIS_BEFORE
        int root = next - 1;
        for (int entry = 0; entry < entries; entry++) {
            int length = 0;
            if (book->counts[entry] > 0) {
                for (int at = entry; at != root; at = parents[at]) {
                    length++;
                }
            }
            book->lengths[entry] = (uint8_t)(length < 255 ? length : 255);
            longest = length > longest ? length : longest;
        }
        if (longest <= 24) {
            break;
        }
    }
    free(weights);
    free(parents);
    free(heap);
    // Each code is the lowest one free of its length, in the entries' order;
    // `ends[length]` is the next one, when a branch is open there.
    uint32_t open[33] = {0};
    bool first = true;
    for (int entry = 0; entry < entries; entry++) {
        int length = book->lengths[entry];
        if (length == 0) {
            continue;
        }
        // `open[n]`: a branch `n` deep, as the top bits of 32; 0 for none.
        uint32_t code = 0;
        if (first) {
            first = false;
            for (int deep = 1; deep <= length; deep++) {
                open[deep] = 1u << (32 - deep);
            }
        } else {
            int deep = length;
            while (deep > 0 && open[deep] == 0) {
                deep--;
            }
            code = open[deep];
            open[deep] = 0;
            for (int below = length; below > deep; below--) {
                open[below] = code + (1u << (32 - below));
            }
        }
        // Written from its top bit.
        uint32_t turned = 0;
        for (int bit = 0; bit < length; bit++) {
            turned |= (code >> (31 - bit) & 1) << bit;
        }
        book->codes[entry] = turned;
    }
}

// Rounds one block in `every` and gives the bits they take, making the
// tables for them.
static double vorbis_try(Vorbis *vorbis, float louder, size_t every) {
    for (int book = 0; book < VORBIS_BOOKS; book++) {
        memset(vorbis->books[book].counts, 0,
               sizeof(uint32_t) * (size_t)vorbis->books[book].entries);
    }
    double bits = 0;
    for (size_t block = 0; block < vorbis->count; block += every) {
        vorbis_round(vorbis, block, louder);
        bits += (double)vorbis_write(vorbis, block, NULL) + 14;  // to the end of a byte, and its length
    }
    for (int index = 0; index < VORBIS_BOOKS; index++) {
        VorbisBook *book = &vorbis->books[index];
        vorbis_make_codes(book);
        for (int entry = 0; entry < book->entries; entry++) {
            bits += (double)book->counts[entry] * book->lengths[entry];
        }
    }
    return bits;
}

// ----- The file -------------------------------------------------------------------------

typedef struct VorbisPages {
    SoundBits *out;
    uint32_t number;
    SoundBits body;
    uint8_t laces[255];
    int count;
    int64_t position;  // after the last whole packet in the page
    bool goes_on;      // the page starts inside a packet
} VorbisPages;

// Writes a page; `flags`: 2 for the first, 4 for the last.
static void vorbis_page(VorbisPages *pages, int flags) {
    static const char start[] = "OggS";
    SoundBits page = {0};
    for (int index = 0; index < 4; index++) {
        sound_bits(&page, (uint32_t)start[index], 8);
    }
    sound_bits(&page, 0, 8);
    sound_bits(&page, (uint32_t)flags | pages->goes_on, 8);
    for (int byte = 0; byte < 8; byte++) {
        sound_bits(&page, (uint32_t)((uint64_t)pages->position >> (8 * byte)) & 0xFF, 8);
    }
    // The stream's number, any; the page's; its checksum, once known.
    sound_bits(&page, 0x44657374, 32);
    for (int byte = 0; byte < 4; byte++) {
        sound_bits(&page, pages->number >> (8 * byte) & 0xFF, 8);
    }
    sound_bits(&page, 0, 32);
    sound_bits(&page, (uint32_t)pages->count, 8);
    for (int index = 0; index < pages->count; index++) {
        sound_bits(&page, pages->laces[index], 8);
    }
    for (size_t index = 0; index < pages->body.length; index++) {
        sound_bits(&page, pages->body.bytes[index], 8);
    }
    static const uint32_t polynomial = 0x04C11DB7;
    uint32_t crc = 0;
    for (size_t index = 0; index < page.length; index++) {
        crc ^= (uint32_t)page.bytes[index] << 24;
        for (int bit = 0; bit < 8; bit++) {
            crc = crc & 0x80000000 ? crc << 1 ^ polynomial : crc << 1;
        }
    }
    for (int byte = 0; byte < 4; byte++) {
        page.bytes[22 + byte] = (unsigned char)(crc >> (8 * byte));
    }
    for (size_t index = 0; index < page.length; index++) {
        sound_bits(pages->out, page.bytes[index], 8);
    }
    free(page.bytes);
    pages->number++;
    pages->count = 0;
    pages->body.length = 0;
    pages->position = -1;
    pages->goes_on = false;
}

// Adds a packet, which ends at sample `position`, and empties it.
static void vorbis_packet(VorbisPages *pages, VorbisBits *packet, int64_t position) {
    vorbis_bits_end(packet);
    size_t length = packet->out.length, at = 0;
    for (;;) {
        if (pages->count == 255) {
            vorbis_page(pages, 0);
            pages->goes_on = at > 0;
        }
        size_t part = length - at < 255 ? length - at : 255;
        pages->laces[pages->count++] = (uint8_t)part;
        for (size_t index = 0; index < part; index++) {
            sound_bits(&pages->body, packet->out.bytes[at + index], 8);
        }
        at += part;
        if (part < 255) {
            break;
        }
    }
    pages->position = position;
    packet->out.length = 0;
}

static void vorbis_name(VorbisBits *out, int kind) {
    vorbis_bits(out, (uint32_t)kind, 8);
    for (const char *at = "vorbis"; *at != '\0'; at++) {
        vorbis_bits(out, (uint32_t)*at, 8);
    }
}

// A whole number as Vorbis writes its tables' numbers.
static void vorbis_number(VorbisBits *out, int number) {
    vorbis_bits(out, (uint32_t)abs(number) | 788u << 21 | (number < 0 ? 1u << 31 : 0), 32);
}

static void vorbis_setup(const Vorbis *vorbis, VorbisBits *out) {
    vorbis_name(out, 5);
    vorbis_bits(out, VORBIS_BOOKS - 1, 8);
    for (int index = 0; index < VORBIS_BOOKS; index++) {
        const VorbisBook *book = &vorbis->books[(index + VORBIS_LINE_BOOKS) % VORBIS_BOOKS];
        vorbis_bits(out, 0x564342, 24);
        vorbis_bits(out, (uint32_t)book->together, 16);
        vorbis_bits(out, (uint32_t)book->entries, 24);
        // Lengths in no order, some entries without a code.
        vorbis_bits(out, 2, 2);
        for (int entry = 0; entry < book->entries; entry++) {
            vorbis_bits(out, book->lengths[entry] > 0, 1);
            if (book->lengths[entry] > 0) {
                vorbis_bits(out, book->lengths[entry] - 1u, 5);
            }
        }
        if (book->step == 0) {
            vorbis_bits(out, 0, 4);
            continue;
        }
        vorbis_bits(out, 1, 4);
        vorbis_number(out, -book->size * book->step);
        vorbis_number(out, book->step);
        vorbis_bits(out, 4, 4);  // numbers of five bits
        vorbis_bits(out, 0, 1);
        for (int number = 0; number <= 2 * book->size; number++) {
            vorbis_bits(out, (uint32_t)number, 5);
        }
    }
    vorbis_bits(out, 0, 6);
    vorbis_bits(out, 0, 16);
    // The floors of short and long blocks: points four at a time, and those
    // left.
    vorbis_bits(out, 1, 6);
    for (int is_long = 0; is_long < 2; is_long++) {
        const VorbisSize *size = &vorbis->sizes[is_long];
        int fours = size->bands / 4, left = size->bands % 4;
        vorbis_bits(out, 1, 16);
        vorbis_bits(out, (uint32_t)(fours + (left > 0)), 5);
        for (int part = 0; part < fours; part++) {
            vorbis_bits(out, 0, 4);
        }
        if (left > 0) {
            vorbis_bits(out, fours > 0, 4);
        }
        for (int kind = 0; kind < 2; kind++) {
            int points = kind == 0 && fours > 0 ? 4 : left;
            if (points == 0 || (kind == 1 && fours == 0)) {
                continue;
            }
            vorbis_bits(out, (uint32_t)points - 1, 3);
            vorbis_bits(out, 0, 2);
            vorbis_bits(out, (uint32_t)VORBIS_PLACE(VORBIS_FLOOR_BOOK + is_long) + 1, 8);
        }
        vorbis_bits(out, 1, 2);  // two heights for each level
        int range = 0;
        while (1 << range < size->lines) {
            range++;
        }
        vorbis_bits(out, (uint32_t)range, 4);
        for (int point = 2; point < size->bands + 2; point++) {
            vorbis_bits(out, (uint32_t)size->places[size->order[point]], range);
        }
    }
    // How the lines of each are written.
    vorbis_bits(out, 1, 6);
    for (int is_long = 0; is_long < 2; is_long++) {
        const VorbisSize *size = &vorbis->sizes[is_long];
        vorbis_bits(out, 1, 16);
        vorbis_bits(out, 0, 24);
        vorbis_bits(out, (uint32_t)(size->groups * size->group), 24);
        vorbis_bits(out, (uint32_t)size->group - 1, 24);
        vorbis_bits(out, VORBIS_KINDS - 1, 6);
        vorbis_bits(out, (uint32_t)VORBIS_PLACE(VORBIS_KIND_BOOK + is_long), 8);
        for (int kind = 0; kind < VORBIS_KINDS; kind++) {
            for (int turn = 0; turn < 3; turn++) {
                vorbis_bits(out, vorbis_kinds[kind].books[turn] >= 0, 1);
            }
            vorbis_bits(out, 0, 1);
        }
        for (int kind = 0; kind < VORBIS_KINDS; kind++) {
            for (int turn = 0; turn < 3; turn++) {
                if (vorbis_kinds[kind].books[turn] >= 0) {
                    vorbis_bits(out, (uint32_t)VORBIS_PLACE(vorbis_kinds[kind].books[turn]), 8);
                }
            }
        }
    }
    // Short and long blocks: their channels, floors and lines, then the
    // blocks themselves.
    vorbis_bits(out, 1, 6);
    for (int is_long = 0; is_long < 2; is_long++) {
        vorbis_bits(out, 0, 16);
        vorbis_bits(out, 0, 1);
        vorbis_bits(out, vorbis->joined, 1);
        if (vorbis->joined) {
            vorbis_bits(out, 0, 8);
            vorbis_bits(out, 0, 1);
            vorbis_bits(out, 1, 1);
        }
        vorbis_bits(out, 0, 2);
        vorbis_bits(out, 0, 8);
        vorbis_bits(out, (uint32_t)is_long, 8);
        vorbis_bits(out, (uint32_t)is_long, 8);
    }
    vorbis_bits(out, 1, 6);
    for (int is_long = 0; is_long < 2; is_long++) {
        vorbis_bits(out, (uint32_t)is_long, 1);
        vorbis_bits(out, 0, 32);
        vorbis_bits(out, (uint32_t)is_long, 8);
    }
    vorbis_bits(out, 1, 1);
}

// `length` samples as an Ogg Vorbis file of about `bitrate` thousand bits a
// second, or less when that is more than the ear needs.
static void sound_vorbis(SoundBits *out, const double *samples, int64_t length, int rate,
                         int channels, int bitrate) {
    Vorbis *vorbis = vorbis_room(1, sizeof *vorbis);
    vorbis->channels = channels;
    vorbis->rate = rate;
    int64_t total = length / channels;
    // Blocks of about the same time at each rate.
    int lines = rate > 26000 ? 1024 : rate > 13000 ? 512 : 256;
    double each = (double)bitrate / channels * 44100.0 / fmin(fmax(rate, 32000), 48000);
    double highest = each >= 90 ? 24000 : each >= 80 ? 20500 : each >= 64 ? 19000 : each >= 48 ? 16500
                   : each >= 32 ? 13500 : each >= 20 ? 9000 : 6000;
    // (stb_vorbis reads smaller ones than 128 wrong.)
    vorbis_set_size(vorbis, &vorbis->sizes[0], 128, 16, highest);
    vorbis_set_size(vorbis, &vorbis->sizes[1], lines, 32, highest);
    for (int height = 0; height < 256; height++) {
        vorbis->heights[height] = (float)(1.0649863e-07 * pow(1.0649863, height));
    }
    for (int index = 0; index < VORBIS_BOOKS; index++) {
        VorbisBook *book = &vorbis->books[index];
        if (index < VORBIS_LINE_BOOKS) {
            book->together = vorbis_shapes[index][0];
            book->size = vorbis_shapes[index][1];
            book->step = vorbis_shapes[index][2];
            book->entries = 1;
            for (int part = 0; part < book->together; part++) {
                book->entries *= 2 * book->size + 1;
            }
        } else {
            bool kinds = index >= VORBIS_KIND_BOOK;
            book->together = kinds ? VORBIS_WORD : 1;
            book->entries = kinds ? VORBIS_KINDS * VORBIS_KINDS : VORBIS_LEVELS;
        }
        book->counts = vorbis_room((size_t)book->entries, sizeof *book->counts);
        book->lengths = vorbis_room((size_t)book->entries, sizeof *book->lengths);
        book->codes = vorbis_room((size_t)book->entries, sizeof *book->codes);
    }
    vorbis_cut(vorbis, samples, total);
    size_t places = vorbis->count * (size_t)channels;
    vorbis->values = vorbis_room(vorbis->lines * (size_t)channels, sizeof *vorbis->values);
    vorbis->numbers = vorbis_room(vorbis->lines * (size_t)channels, sizeof *vorbis->numbers);
    vorbis->masks = vorbis_room(places * 2 * VORBIS_POINTS, sizeof *vorbis->masks);
    vorbis->points = vorbis_room(places * (VORBIS_POINTS + 2), sizeof *vorbis->points);
    vorbis->silent = vorbis_room(places, sizeof *vorbis->silent);
    vorbis->work = vorbis_room((size_t)lines * 4, sizeof *vorbis->work);
    // The channels in Vorbis's order: the center is second, the low one last.
    static const uint8_t orders[8][8] = {{0},
                                         {0, 1},
                                         {0, 2, 1},
                                         {0, 1, 2, 3},
                                         {0, 2, 1, 3, 4},
                                         {0, 2, 1, 4, 5, 3},
                                         {0, 2, 1, 5, 6, 4, 3},
                                         {0, 2, 1, 6, 7, 4, 5, 3}};
    for (size_t block = 0; block < vorbis->count; block++) {
        for (int channel = 0; channel < channels; channel++) {
            vorbis_read(vorbis, samples, total, block, channel, orders[channels - 1][channel]);
            vorbis_mask(vorbis, block, channel);
        }
    }

    // The floors' height for the bitrate, tried on some hundred blocks: the
    // bits go down nearly as a line. Never lower than 40 decibels under what
    // the ear misses: a simple sound needs no more.
    size_t every = vorbis->count / 300 + 1;
    double tried = 0;
    for (size_t block = 0; block < vorbis->count; block += every) {
        tried += vorbis->sizes[vorbis->blocks[block].is_long].lines;
    }
    double wanted = tried / rate * bitrate * 1000.0;
    float low = -72.0f, high = 110.0f, louder = low;
    vorbis_try(vorbis, 0, every);
    vorbis->joined = channels == 2 && vorbis->together < vorbis->apart;
    if (vorbis_try(vorbis, low, every) > wanted) {
        for (int turn = 0; turn < 9; turn++) {
            louder = (low + high) / 2;
            if (vorbis_try(vorbis, louder, every) > wanted) {
                low = louder;
            } else {
                high = louder;
            }
        }
        louder = high;
    }
    vorbis_try(vorbis, louder, 1);

    VorbisPages pages = {.out = out};
    VorbisBits packet = {0};
    vorbis_name(&packet, 1);
    vorbis_bits(&packet, 0, 32);
    vorbis_bits(&packet, (uint32_t)channels, 8);
    vorbis_bits(&packet, (uint32_t)rate, 32);
    vorbis_bits(&packet, 0, 32);
    vorbis_bits(&packet, (uint32_t)bitrate * 1000, 32);
    vorbis_bits(&packet, 0, 32);
    for (int is_long = 0; is_long < 2; is_long++) {
        int power = 0;
        while (1 << power < 2 * vorbis->sizes[is_long].lines) {
            power++;
        }
        vorbis_bits(&packet, (uint32_t)power, 4);
    }
    vorbis_bits(&packet, 1, 1);
    vorbis_packet(&pages, &packet, 0);
    vorbis_page(&pages, 2);
    vorbis_name(&packet, 3);
    static const char maker[] = "Destrier";
    vorbis_bits(&packet, sizeof maker - 1, 32);
    for (size_t index = 0; index < sizeof maker - 1; index++) {
        vorbis_bits(&packet, (uint32_t)maker[index], 8);
    }
    vorbis_bits(&packet, 0, 32);
    vorbis_bits(&packet, 1, 1);
    vorbis_packet(&pages, &packet, 0);
    vorbis_setup(vorbis, &packet);
    vorbis_packet(&pages, &packet, 0);
    vorbis_page(&pages, 0);
    for (size_t block = 0; block < vorbis->count; block++) {
        vorbis_write(vorbis, block, &packet);
        // The last one ends where the samples do.
        int64_t end = vorbis->blocks[block].middle;
        vorbis_packet(&pages, &packet, end < total && block + 1 < vorbis->count ? end : total);
        if (block + 1 == vorbis->count) {
            vorbis_page(&pages, 4);
        } else if (block == 0 || pages.body.length > 4096) {
            // (ffmpeg cuts the last block short only after another page.)
            vorbis_page(&pages, 0);
        }
    }
    free(pages.body.bytes);
    free(packet.out.bytes);
    for (int is_long = 0; is_long < 2; is_long++) {
        free(vorbis->sizes[is_long].window);
        free(vorbis->sizes[is_long].turns);
        free(vorbis->sizes[is_long].circle);
    }
    for (int book = 0; book < VORBIS_BOOKS; book++) {
        free(vorbis->books[book].counts);
        free(vorbis->books[book].lengths);
        free(vorbis->books[book].codes);
    }
    free(vorbis->blocks);
    free(vorbis->values);
    free(vorbis->numbers);
    free(vorbis->masks);
    free(vorbis->points);
    free(vorbis->silent);
    free(vorbis->work);
    free(vorbis);
}
