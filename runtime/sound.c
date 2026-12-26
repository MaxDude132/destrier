// The `sound` module's runtime part: a mixer that plays WAV and Ogg Vorbis
// files, the same C on the desktop and in a page.
//
// Commands cross from Destrier as numbers (`sound_run`, ten a command: what,
// file, channel, volume or level, loop, pitch, pan, fade or glide, when,
// seconds), with the files and channel names they point to. Each sound playing is a voice reading its file's
// bytes as it goes: WAV samples straight from the file, Ogg Vorbis decoded a
// piece at a time by stb_vorbis, so that music takes little memory. Voices
// are resampled to the output's rate (linearly), mixed in stereo and
// clipped.
//
// - natively, SDL3's audio (loaded when the first sound plays, like the
//   window in graphics.c) asks for samples from its own thread; the mixer's
//   lock keeps it apart from the commands;
// - in a page, `destrier.js` asks for samples (`destrier_sound_mix`) a
//   little ahead of Web Audio's clock, once the person has clicked or
//   pressed a key.
//
// With DESTRIER_SOUND_CAPTURE set to a path, a native program opens no
// device: what it plays is mixed into that file (32-bit float WAV), 1/60 s
// for each frame of an app captured by graphics.c, and `wait` mixes until
// the sounds it waits for end. Tests use it.
//
// A program that only passes commands along (a page or an app that never
// calls `play`) gets the first part alone: commands that do nothing.

#ifndef DESTRIER_SOUND_PLAYER

void destrier_sound_run(List *numbers, List *files, List *names) {
    (void)numbers;
    (void)files;
    (void)names;
}

#else

// stb_vorbis's declarations; its code is at the end of this file (and of
// the runtime): it leaves macros behind, such as `L` and `CHECK`.
#define STB_VORBIS_NO_STDIO
#define STB_VORBIS_NO_PUSHDATA_API
#define STB_VORBIS_HEADER_ONLY
#include "stb_vorbis.h"
#undef STB_VORBIS_HEADER_ONLY

// The sounds heard at once. Those that wait for their time are not counted.
#define SOUND_HEARD 32
#define SOUND_CHANNELS 32
#define SOUND_PIECE 2048
#define SOUND_MIX 4096

typedef struct SoundVoice {
    // Set by the mixer when it ends: its file is let go by the next command.
    int finished;
    String *bytes;
    int kind;  // 1 WAV, 2 Ogg Vorbis
    // WAV
    const unsigned char *data;
    int64_t frames;
    int channels;
    int bits;
    int is_float;
    int block;
    // Ogg Vorbis: frames [start, start + length) decoded, in stereo.
    stb_vorbis *vorbis;
    float piece[2 * (SOUND_PIECE + 1)];
    int64_t start;
    int length;
    double rate;
    double position;
    // Its first frame, once read: what comes after the last one in a loop.
    float opening[2];
    double volume;
    double pitch;
    double pan;
    // Fading: the gain now (0 to 1) and its change at each frame; a voice
    // stopping ends when it reaches 0.
    double fade_gain;
    double fade_step;
    int stopping;
    int loop;
    int channel;  // in sound_channels, or -1
    uint64_t order;
    // The frames to wait before it starts; with `follows`, the end of the
    // voice of that order, then these.
    int64_t delay;
    uint64_t follows;
    // The frames until a sound that starts later on its channel takes the
    // place of this one, which loops (-1: none does), fading over
    // `cut_fade` seconds.
    int64_t cut;
    double cut_fade;
    // Moving to another volume, pitch and pan (`tune`): the frames left,
    // and the change at each.
    int64_t glide;
    double volume_step;
    double pitch_step;
    double pan_step;
} SoundVoice;

typedef struct SoundChannel {
    char *name;
    double volume;
    // When its last sound started, or will, on the mixer's clock (-1: none
    // did), and its order.
    int64_t started;
    uint64_t last;
} SoundChannel;

static pthread_mutex_t sound_lock = PTHREAD_MUTEX_INITIALIZER;
// The sounds that play or wait, from the first given to the last, so that
// one queued after another is mixed after it: it starts at the frame where
// the other ends.
static SoundVoice **sound_voices = NULL;
static int sound_voice_count = 0;
static int sound_voice_room = 0;
static SoundChannel sound_channels[SOUND_CHANNELS];
static int sound_channel_count = 0;
static double sound_master = 1.0;
static double sound_rate = 48000.0;
// The frames mixed since the start.
static int64_t sound_clock = 0;
static uint64_t sound_order = 0;
static float sound_mixed[2 * SOUND_MIX];
// 0 not started, 1 playing (a device, a capture or a page), 2 the device
// opening (sound_start), -1 no sound.
static int sound_state = 0;

// ----- WAV files ---------------------------------------------------------------------------

static uint32_t sound_u32(const unsigned char *at) {
    return (uint32_t)at[0] | (uint32_t)at[1] << 8 | (uint32_t)at[2] << 16 | (uint32_t)at[3] << 24;
}

static uint16_t sound_u16(const unsigned char *at) {
    return (uint16_t)(at[0] | at[1] << 8);
}

// Reads a WAV file's format and samples into `voice`; 0 when it cannot.
static int sound_open_wav(SoundVoice *voice, String *bytes) {
    const unsigned char *at = (const unsigned char *)bytes->bytes;
    int64_t length = bytes->length;
    int64_t offset = 12;
    int format = 0;
    voice->data = NULL;
    while (offset + 8 <= length) {
        uint32_t size = sound_u32(at + offset + 4);
        const unsigned char *body = at + offset + 8;
        int64_t left = length - offset - 8;
        if (memcmp(at + offset, "fmt ", 4) == 0 && size >= 16 && left >= 16) {
            format = sound_u16(body);
            voice->channels = sound_u16(body + 2);
            voice->rate = (double)sound_u32(body + 4);
            voice->block = sound_u16(body + 12);
            voice->bits = sound_u16(body + 14);
            if (format == 0xFFFE && size >= 26 && left >= 26) {
                format = sound_u16(body + 24);
            }
        } else if (memcmp(at + offset, "data", 4) == 0) {
            int64_t taken = (int64_t)size < left ? (int64_t)size : left;
            voice->data = body;
            voice->frames = voice->block > 0 ? taken / voice->block : 0;
            break;
        }
        offset += 8 + (int64_t)size + (size & 1);
    }
    if (voice->data == NULL || voice->channels < 1 || voice->rate <= 0 || voice->block <= 0 ||
        voice->block < voice->channels * (voice->bits / 8)) {
        return 0;
    }
    if (format == 3 && voice->bits == 32) {
        voice->is_float = 1;
        return 1;
    }
    voice->is_float = 0;
    return format == 1 && (voice->bits == 8 || voice->bits == 16 || voice->bits == 24 ||
                           voice->bits == 32);
}

static float sound_wav_sample(const SoundVoice *voice, const unsigned char *at) {
    if (voice->is_float) {
        float value;
        memcpy(&value, at, 4);
        return value;
    }
    switch (voice->bits) {
    case 8:
        return ((float)at[0] - 128.0f) / 128.0f;
    case 16:
        return (float)(int16_t)sound_u16(at) / 32768.0f;
    case 24: {
        int32_t value = (int32_t)((uint32_t)at[0] << 8 | (uint32_t)at[1] << 16 | (uint32_t)at[2] << 24);
        return (float)(value >> 8) / 8388608.0f;
    }
    default:
        return (float)(int32_t)sound_u32(at) / 2147483648.0f;
    }
}

// ----- Samples as a file (`encode`) ------------------------------------------------------

// The samples to write: a list's, the channels' one after the other, or
// those of an open WAV file, read as they are written.
typedef struct SoundSamples {
    const double *given;
    const SoundVoice *file;
    int channels;
} SoundSamples;

// A sample from -1 to 1. A file's largest number is 1, as `sound_sixteen`
// writes it: 16 bits a sample come out as they went in.
static inline double sound_sample(const SoundSamples *samples, int64_t frame, int channel) {
    if (samples->given != NULL) {
        return samples->given[frame * samples->channels + channel];
    }
    const SoundVoice *file = samples->file;
    const unsigned char *at = file->data + frame * file->block + channel * (file->bits / 8);
    if (file->bits == 16) {
        return (double)(int16_t)sound_u16(at) / 32767.0;
    }
    return (double)sound_wav_sample(file, at);
}

// Bits written from the highest down, as FLAC has them.
typedef struct SoundBits {
    unsigned char *bytes;
    size_t length, capacity;
    uint64_t held;  // the bits not written yet, in its low `count` bits
    int count;
} SoundBits;

static void sound_bits(SoundBits *out, uint32_t value, int count) {
    if (out->length + 16 > out->capacity) {
        out->capacity = out->capacity * 2 + 65536;
        out->bytes = realloc(out->bytes, out->capacity);
        if (out->bytes == NULL) {
            out_of_memory();
        }
    }
    out->held = out->held << count | (count < 32 ? value & ((1u << count) - 1) : value);
    out->count += count;
    while (out->count >= 8) {
        out->count -= 8;
        out->bytes[out->length++] = (unsigned char)(out->held >> out->count);
    }
}

static void sound_bits_align(SoundBits *out) {
    if (out->count > 0) {
        sound_bits(out, 0, 8 - out->count);
    }
}

// Whole numbers (their sign in the lowest bit) are written as `parameter`
// low bits, after the rest as that many zeros and a one (Rice's code).
static void sound_rice(SoundBits *out, uint32_t value, int parameter) {
    uint32_t zeros = value >> parameter;
    while (zeros >= 24) {
        sound_bits(out, 0, 24);
        zeros -= 24;
    }
    sound_bits(out, 1, (int)zeros + 1);
    if (parameter > 0) {
        sound_bits(out, value, parameter);
    }
}

static uint32_t sound_crc(const unsigned char *bytes, size_t length, uint32_t polynomial, int bits) {
    uint32_t crc = 0, top = 1u << (bits - 1), mask = (top << 1) - 1;
    for (size_t index = 0; index < length; index++) {
        crc ^= (uint32_t)bytes[index] << (bits - 8);
        for (int bit = 0; bit < 8; bit++) {
            crc = (crc & top ? crc << 1 ^ polynomial : crc << 1) & mask;
        }
    }
    return crc;
}

#define FLAC_BLOCK 4096
#define FLAC_PARTS 8       // the most orders of parts of a block tried
#define FLAC_PARAMETER 30  // the largest Rice parameter

// The bits `count` numbers of sum `sum` take, about, with the best
// parameter, which goes in `*parameter`.
static uint64_t sound_rice_cost(uint64_t sum, uint32_t count, int *parameter) {
    int best = 0;
    while (best < FLAC_PARAMETER && ((uint64_t)count << (best + 1)) < sum + count / 2) {
        best++;
    }
    uint64_t cost = UINT64_MAX;
    for (int tried = best > 0 ? best - 1 : 0; tried <= best + 1 && tried <= FLAC_PARAMETER; tried++) {
        uint64_t bits = (uint64_t)count * (uint64_t)(tried + 1) + (sum >> tried);
        if (bits < cost) {
            cost = bits;
            *parameter = tried;
        }
    }
    return cost;
}

// How a channel of a block is written.
typedef struct FlacPlan {
    int order;       // each sample is guessed from this many before it
    int parts;       // the leftovers are cut into 2^parts parts
    uint64_t cost;   // in bits, about
    int32_t left[FLAC_BLOCK];  // what is left after the guess
    int parameters[1 << FLAC_PARTS];
} FlacPlan;

static uint32_t sound_folded(int32_t value) {
    return (uint32_t)value << 1 ^ (uint32_t)(value >> 31);
}

static void sound_flac_plan(const int32_t *samples, int count, int bits,
                            int32_t tried[5][FLAC_BLOCK], FlacPlan *plan) {
    // The order with the smallest leftovers.
    uint64_t least = UINT64_MAX;
    plan->order = 0;
    memcpy(tried[0], samples, sizeof(int32_t) * (size_t)count);
    for (int order = 0; order <= 4 && order < count; order++) {
        uint64_t sum = 0;
        for (int index = order; index < count; index++) {
            if (order > 0) {
                tried[order][index] = tried[order - 1][index] - tried[order - 1][index - 1];
            }
            if (index >= 4) {
                int32_t value = tried[order][index];
                sum += (uint64_t)(value < 0 ? -(int64_t)value : value);
            }
        }
        if (sum < least) {
            least = sum;
            plan->order = order;
        }
    }
    memcpy(plan->left, tried[plan->order], sizeof(int32_t) * (size_t)count);
    // The parts that make it smallest.
    plan->cost = UINT64_MAX;
    for (int parts = 0; parts <= FLAC_PARTS; parts++) {
        int size = count >> parts;
        if (size << parts != count || size <= plan->order) {
            break;
        }
        int parameters[1 << FLAC_PARTS];
        uint64_t cost = (uint64_t)(plan->order * bits);
        for (int part = 0; part < 1 << parts; part++) {
            int from = part == 0 ? plan->order : part * size;
            uint64_t sum = 0;
            for (int index = from; index < (part + 1) * size; index++) {
                sum += sound_folded(plan->left[index]);
            }
            cost += 5 + sound_rice_cost(sum, (uint32_t)((part + 1) * size - from),
                                        &parameters[part]);
        }
        if (cost < plan->cost) {
            plan->cost = cost;
            plan->parts = parts;
            memcpy(plan->parameters, parameters, sizeof parameters);
        }
    }
}

static void sound_flac_channel(SoundBits *out, const int32_t *samples, int count, int bits,
                               const FlacPlan *plan) {
    bool same = true;
    for (int index = 1; index < count && same; index++) {
        same = samples[index] == samples[0];
    }
    if (same) {
        sound_bits(out, 0, 8);  // one value for the whole block
        sound_bits(out, (uint32_t)samples[0], bits);
        return;
    }
    if (plan->cost >= (uint64_t)count * (uint64_t)bits) {
        sound_bits(out, 1 << 1, 8);  // as they are (noise)
        for (int index = 0; index < count; index++) {
            sound_bits(out, (uint32_t)samples[index], bits);
        }
        return;
    }
    sound_bits(out, (uint32_t)(8 | plan->order) << 1, 8);
    for (int index = 0; index < plan->order; index++) {
        sound_bits(out, (uint32_t)samples[index], bits);
    }
    sound_bits(out, 1, 2);  // parameters of five bits
    sound_bits(out, (uint32_t)plan->parts, 4);
    int size = count >> plan->parts;
    for (int part = 0; part < 1 << plan->parts; part++) {
        sound_bits(out, (uint32_t)plan->parameters[part], 5);
        for (int index = part == 0 ? plan->order : part * size; index < (part + 1) * size;
             index++) {
            sound_rice(out, sound_folded(plan->left[index]), plan->parameters[part]);
        }
    }
}

static int32_t sound_sixteen(double sample) {
    double scaled = sample * 32767.0;
    return scaled >= 32767.0 ? 32767 : scaled <= -32768.0 ? -32768 : (int32_t)lrint(scaled);
}

static void sound_flac(SoundBits *out, const SoundSamples *samples, int64_t length, int rate,
                       int channels) {
    int64_t total = length / channels;
    static const char start[] = "fLaC\x80\0\0\x22";
    for (int index = 0; index < 8; index++) {
        sound_bits(out, (unsigned char)start[index], 8);
    }
    sound_bits(out, FLAC_BLOCK, 16);
    sound_bits(out, FLAC_BLOCK, 16);
    sound_bits(out, 0, 24);  // the smallest and largest frames: not told
    sound_bits(out, 0, 24);
    sound_bits(out, (uint32_t)rate, 20);
    sound_bits(out, (uint32_t)channels - 1, 3);
    sound_bits(out, 15, 5);
    sound_bits(out, (uint32_t)(total >> 32), 4);
    sound_bits(out, (uint32_t)total, 32);
    for (int index = 0; index < 4; index++) {
        sound_bits(out, 0, 32);  // the samples' MD5: not told
    }
    typedef struct Work {
        // Each channel; for two, also their middle and their difference.
        int32_t channels[8][FLAC_BLOCK];
        FlacPlan plans[8];
        int32_t tried[5][FLAC_BLOCK];
    } Work;
    Work *work = malloc(sizeof *work);
    if (work == NULL) {
        out_of_memory();
    }
    for (int64_t frame = 0; frame * FLAC_BLOCK < total; frame++) {
        int64_t from = frame * FLAC_BLOCK;
        int count = (int)(total - from < FLAC_BLOCK ? total - from : FLAC_BLOCK);
        for (int channel = 0; channel < channels; channel++) {
            for (int index = 0; index < count; index++) {
                work->channels[channel][index] =
                    sound_sixteen(sound_sample(samples, from + index, channel));
            }
            sound_flac_plan(work->channels[channel], count, 16, work->tried, &work->plans[channel]);
        }
        // The two channels of the four to write, and FLAC's number for them.
        int first = 0, second = 1, how = channels - 1;
        if (channels == 2) {
            for (int index = 0; index < count; index++) {
                int32_t left = work->channels[0][index], right = work->channels[1][index];
                work->channels[2][index] = (left + right) >> 1;
                work->channels[3][index] = left - right;
            }
            sound_flac_plan(work->channels[2], count, 16, work->tried, &work->plans[2]);
            sound_flac_plan(work->channels[3], count, 17, work->tried, &work->plans[3]);
            static const int pairs[4][3] = {{0, 1, 1}, {0, 3, 8}, {3, 1, 9}, {2, 3, 10}};
            uint64_t least = UINT64_MAX;
            for (int pair = 0; pair < 4; pair++) {
                uint64_t cost =
                    work->plans[pairs[pair][0]].cost + work->plans[pairs[pair][1]].cost;
                if (cost < least) {
                    least = cost;
                    first = pairs[pair][0];
                    second = pairs[pair][1];
                    how = pairs[pair][2];
                }
            }
        }
        size_t frame_start = out->length;
        sound_bits(out, 0xFFF8, 16);
        // The block's size: 4096, or told in 16 bits; the rate: the file's.
        sound_bits(out, count == FLAC_BLOCK ? 12 : 7, 4);
        sound_bits(out, 0, 4);
        sound_bits(out, (uint32_t)how, 4);
        sound_bits(out, 4 << 1, 4);  // 16 bits a sample
        // The frame's number, as UTF-8 writes one.
        if (frame < 0x80) {
            sound_bits(out, (uint32_t)frame, 8);
        } else {
            int more = 1;
            while (more < 6 && frame >> (6 * more + 6 - more) != 0) {
                more++;
            }
            sound_bits(out, (0xFF80u >> more & 0xFF) | (uint32_t)(frame >> (6 * more)), 8);
            for (int index = more - 1; index >= 0; index--) {
                sound_bits(out, 0x80 | ((uint32_t)(frame >> (6 * index)) & 0x3F), 8);
            }
        }
        if (count != FLAC_BLOCK) {
            sound_bits(out, (uint32_t)count - 1, 16);
        }
        sound_bits(out, sound_crc(out->bytes + frame_start, out->length - frame_start, 0x07, 8), 8);
        for (int channel = 0; channel < channels; channel++) {
            int written = channels == 2 ? (channel == 0 ? first : second) : channel;
            int bits = channels == 2 && written == 3 ? 17 : 16;
            sound_flac_channel(out, work->channels[written], count, bits, &work->plans[written]);
        }
        sound_bits_align(out);
        sound_bits(out, sound_crc(out->bytes + frame_start, out->length - frame_start, 0x8005, 16),
                   16);
    }
    free(work);
}

static void sound_wav(SoundBits *out, const SoundSamples *samples, int64_t length, int rate,
                      int channels) {
    uint32_t size = (uint32_t)(length * 2);
    const uint32_t head[] = {0x46464952, 36 + size, 0x45564157, 0x20746D66, 16,
                             1 | (uint32_t)channels << 16, (uint32_t)rate,
                             (uint32_t)(rate * channels * 2), (uint32_t)channels * 2 | 16 << 16,
                             0x61746164, size};
    for (size_t index = 0; index < sizeof head / sizeof *head; index++) {
        for (int byte = 0; byte < 4; byte++) {
            sound_bits(out, head[index] >> (8 * byte) & 0xFF, 8);
        }
    }
    for (int64_t index = 0; index < length; index++) {
        uint32_t value = (uint32_t)sound_sixteen(sound_sample(samples, index / channels, (int)(index % channels)));
        sound_bits(out, value & 0xFF, 8);
        sound_bits(out, value >> 8 & 0xFF, 8);
    }
}

#include "mp3.c"
#include "vorbis.c"

static String *sound_written(const SoundSamples *samples, int64_t frames, int rate, int format) {
    SoundBits out = {0};
    int channels = samples->channels;
    int64_t length = frames * channels;
    if (format >= 1000) {
        sound_vorbis(&out, samples, length, rate, channels, format - 1000);
    } else if (format >= 8) {
        sound_mp3(&out, samples, length, rate, channels, format);
    } else if (format == 1) {
        sound_flac(&out, samples, length, rate, channels);
    } else {
        sound_wav(&out, samples, length, rate, channels);
    }
    String *made = destrier_string_new((const char *)out.bytes, (int64_t)out.length);
    free(out.bytes);
    return made;
}

// `encode`: samples (-1 to 1, the channels' one after the other) as a file;
// `format_word` is 0 for WAV, 1 for FLAC (16 bits a sample both) and, from
// 8 on, the thousands of bits a second of an MP3, or 1000 more than those of
// an Ogg Vorbis file. The library checked the rate and the channels.
String *destrier_sound_encode(List *samples, int64_t rate_word, int64_t channels_word,
                              int64_t format_word) {
    int channels = (int)small_value(channels_word);
    SoundSamples given = {.given = (const double *)samples->data, .channels = channels};
    return sound_written(&given, samples->length / channels, (int)small_value(rate_word),
                         (int)small_value(format_word));
}

// `encode_wav`: a WAV file's sound as another file, `format_word` as for
// `encode`. The library checked the file with `destrier_sound_shape`.
String *destrier_sound_encode_wav(String *bytes, int64_t format_word) {
    SoundVoice file = {0};
    if (!sound_open_wav(&file, bytes)) {
        return destrier_string_new("", 0);
    }
    SoundSamples samples = {.file = &file, .channels = file.channels};
    return sound_written(&samples, file.frames, (int)file.rate, (int)small_value(format_word));
}

// What kind of file `bytes` holds: 1 WAV, 2 Ogg, 0 neither (`sound_kind`).
int64_t destrier_sound_kind(String *bytes) {
    const unsigned char *at = (const unsigned char *)bytes->bytes;
    if (bytes->length >= 12 && memcmp(at, "RIFF", 4) == 0 && memcmp(at + 8, "WAVE", 4) == 0) {
        return 1;
    }
    if (bytes->length >= 4 && memcmp(at, "OggS", 4) == 0) {
        return 2;
    }
    return 0;
}

// A WAV file's samples a second, times 65536, and its number of channels;
// 0 when it is not one that can be read.
int64_t destrier_sound_shape(String *bytes) {
    SoundVoice file = {0};
    if (destrier_sound_kind(bytes) != 1 || !sound_open_wav(&file, bytes)) {
        return 0;
    }
    return (int64_t)file.rate * 65536 + file.channels;
}

// Frame `index` of `voice` in stereo; 0 past its end.
static int sound_frame(SoundVoice *voice, int64_t index, float *left, float *right) {
    if (voice->kind == 1) {
        if (index < 0 || index >= voice->frames) {
            return 0;
        }
        const unsigned char *at = voice->data + index * voice->block;
        *left = sound_wav_sample(voice, at);
        *right = voice->channels > 1 ? sound_wav_sample(voice, at + voice->bits / 8) : *left;
        return 1;
    }
    while (index >= voice->start + voice->length) {
        // The next piece, after the last frame of this one (kept for the
        // step between them).
        int kept = voice->length > 0;
        if (kept) {
            voice->piece[0] = voice->piece[2 * (voice->length - 1)];
            voice->piece[1] = voice->piece[2 * (voice->length - 1) + 1];
        }
        int got = stb_vorbis_get_samples_float_interleaved(voice->vorbis, 2, voice->piece + 2 * kept,
                                                           2 * SOUND_PIECE);
        if (got <= 0) {
            return 0;
        }
        voice->start = voice->start + voice->length - kept;
        voice->length = kept + got;
    }
    if (index < voice->start) {
        index = voice->start;
    }
    float *frame = voice->piece + 2 * (index - voice->start);
    *left = frame[0];
    *right = frame[1];
    return 1;
}

// Back to the start of a looping voice; 0 when it cannot.
static int sound_restart(SoundVoice *voice) {
    if (voice->kind == 2) {
        if (!stb_vorbis_seek_start(voice->vorbis)) {
            return 0;
        }
        voice->start = 0;
        voice->length = 0;
    }
    return 1;
}

static double sound_channel_volume(int channel) {
    return channel >= 0 ? sound_channels[channel].volume : 1.0;
}

// The sound that starts at the very frame `voice` ends, or NULL.
static SoundVoice *sound_follower(const SoundVoice *voice) {
    for (int number = 0; number < sound_voice_count; number++) {
        SoundVoice *next = sound_voices[number];
        if (!next->finished && next->follows == voice->order && next->delay == 0) {
            return next;
        }
    }
    return NULL;
}

// How far each frame of the output moves on in the file of `voice`.
static double sound_step(const SoundVoice *voice) {
    return voice->rate / sound_rate * voice->pitch;
}

// `voice` ended: the one queued after it starts `delay` frames from now,
// from the part of a frame (`over`, 0 to 1) by which `voice` ended before
// that one.
static void sound_ended(SoundVoice *voice, int64_t delay, double over) {
    voice->finished = 1;
    for (int number = 0; number < sound_voice_count; number++) {
        SoundVoice *next = sound_voices[number];
        if (!next->finished && next->follows == voice->order) {
            next->follows = 0;
            if (next->delay == 0) {
                next->position = over * sound_step(next);
            }
            next->delay += delay;
            if (next->channel >= 0 && next->order == sound_channels[next->channel].last) {
                sound_channels[next->channel].started = sound_clock + next->delay;
            }
        }
    }
}

// What `voice` is multiplied by in each speaker, without its fading.
static void sound_gains(const SoundVoice *voice, double channel_gain, double *left, double *right) {
    double gain = voice->volume * channel_gain;
    *left = gain * (voice->pan > 0 ? 1.0 - voice->pan : 1.0);
    *right = gain * (voice->pan < 0 ? 1.0 + voice->pan : 1.0);
}

// How many frames `voice` has, once `sound_frame` found none at its end.
static int64_t sound_length(const SoundVoice *voice) {
    return voice->kind == 1 ? voice->frames : voice->start + voice->length;
}

// Mixes `frames` frames into `out` (stereo, interleaved). Under the lock.
static void sound_mix_into(float *out, int frames) {
    memset(out, 0, sizeof(float) * 2 * (size_t)frames);
    for (int number = 0; number < sound_voice_count; number++) {
        SoundVoice *voice = sound_voices[number];
        if (voice->finished || voice->follows != 0) {
            continue;
        }
        if (voice->delay >= frames) {
            voice->delay -= frames;
            continue;
        }
        int first = (int)voice->delay;
        voice->delay = 0;
        double channel_gain = sound_channel_volume(voice->channel) * sound_master;
        double left_gain = 0, right_gain = 0, step = 0;
        int changed = 1;
        for (int frame = first; frame < frames; frame++) {
            if (voice->glide > 0) {
                voice->volume += voice->volume_step;
                voice->pitch += voice->pitch_step;
                voice->pan += voice->pan_step;
                voice->glide--;
                changed = 1;
            }
            if (changed) {
                sound_gains(voice, channel_gain, &left_gain, &right_gain);
                step = sound_step(voice);
                changed = 0;
            }
            if (voice->cut >= 0 && voice->cut-- == 0) {
                if (voice->cut_fade <= 0) {
                    voice->finished = 1;
                    break;
                }
                voice->stopping = 1;
                voice->fade_step = -1.0 / (voice->cut_fade * sound_rate);
            }
            double fade = voice->fade_gain;
            if (voice->fade_step != 0) {
                voice->fade_gain += voice->fade_step;
                if (voice->fade_gain >= 1.0) {
                    voice->fade_gain = 1.0;
                    voice->fade_step = 0;
                } else if (voice->fade_gain <= 0.0) {
                    voice->fade_gain = 0.0;
                    voice->fade_step = 0;
                    if (voice->stopping) {
                        voice->finished = 1;
                        break;
                    }
                }
            }
            int64_t index = (int64_t)voice->position;
            double part = voice->position - (double)index;
            float left, right;
            if (!sound_frame(voice, index, &left, &right)) {
                // Past the end, by less than a step: from there in the next
                // time around, or in the sound queued after it.
                int64_t length = sound_length(voice);
                double past = voice->position - (double)length;
                int again = voice->loop && length > 0 && sound_restart(voice);
                if (again) {
                    voice->position = fmod(past, (double)length);
                    index = (int64_t)voice->position;
                    part = voice->position - (double)index;
                    again = sound_frame(voice, index, &left, &right);
                }
                if (!again) {
                    sound_ended(voice, frame, past / step);
                    break;
                }
            }
            double left_level = left_gain * fade, right_level = right_gain * fade;
            double next_left = left * left_level, next_right = right * right_level;
            if (part > 0) {
                float left_after, right_after;
                if (sound_frame(voice, index + 1, &left_after, &right_after)) {
                    next_left = left_after * left_level;
                    next_right = right_after * right_level;
                } else if (voice->loop) {
                    next_left = voice->opening[0] * left_level;
                    next_right = voice->opening[1] * right_level;
                } else {
                    SoundVoice *next = sound_follower(voice);
                    if (next != NULL) {
                        sound_gains(next, channel_gain, &left_level, &right_level);
                        next_left = next->opening[0] * left_level * next->fade_gain;
                        next_right = next->opening[1] * right_level * next->fade_gain;
                    }
                }
            }
            double left_now = left * left_gain * fade, right_now = right * right_gain * fade;
            out[2 * frame] += (float)(left_now + (next_left - left_now) * part);
            out[2 * frame + 1] += (float)(right_now + (next_right - right_now) * part);
            voice->position += step;
        }
    }
    sound_clock += frames;
    for (int at = 0; at < 2 * frames; at++) {
        out[at] = out[at] > 1.0f ? 1.0f : out[at] < -1.0f ? -1.0f : out[at];
    }
}

// Lets go of the voices that ended, and their files. Under the lock, on
// the program's side.
static void sound_collect(void) {
    int kept = 0;
    for (int number = 0; number < sound_voice_count; number++) {
        SoundVoice *voice = sound_voices[number];
        if (!voice->finished) {
            sound_voices[kept++] = voice;
            continue;
        }
        if (voice->vorbis != NULL) {
            stb_vorbis_close(voice->vorbis);
        }
        destrier_release(voice->bytes);
        free(voice);
    }
    sound_voice_count = kept;
    if (kept == 0) {
        free(sound_voices);
        sound_voices = NULL;
        sound_voice_room = 0;
    }
}

// Whether `voice` is heard now, not waiting for its time.
static int sound_heard(const SoundVoice *voice) {
    return !voice->finished && voice->follows == 0 && voice->delay == 0;
}

// Makes a place for one more sound to be heard: the oldest that plays over
// the others gives way (on a channel, only when there is no such one).
static void sound_make_place(void) {
    for (;;) {
        int heard = 0;
        SoundVoice *oldest = NULL;
        for (int number = 0; number < sound_voice_count; number++) {
            SoundVoice *voice = sound_voices[number];
            if (!sound_heard(voice)) {
                continue;
            }
            heard++;
            if (oldest == NULL || (oldest->channel >= 0 && voice->channel < 0)) {
                oldest = voice;
            }
        }
        if (heard < SOUND_HEARD) {
            return;
        }
        sound_ended(oldest, 0, 0);
    }
}

static int sound_channel(String *name, int make) {
    if (name->length == 0) {
        return -1;
    }
    for (int number = 0; number < sound_channel_count; number++) {
        if (strcmp(sound_channels[number].name, name->bytes) == 0) {
            return number;
        }
    }
    if (!make || sound_channel_count == SOUND_CHANNELS) {
        return -1;
    }
    sound_channels[sound_channel_count].name = strdup(name->bytes);
    sound_channels[sound_channel_count].volume = 1.0;
    sound_channels[sound_channel_count].started = -1;
    sound_channels[sound_channel_count].last = 0;
    return sound_channel_count++;
}

static double sound_pitch(double pitch) {
    return pitch > 0.01 ? (pitch < 100 ? pitch : 100) : 0.01;
}

// Stops the voices on `channel` (all of them with `every`), at once or
// fading out over `fade` seconds.
static void sound_stop_channel(int channel, int every, double fade) {
    for (int number = 0; number < sound_voice_count; number++) {
        SoundVoice *voice = sound_voices[number];
        if (!voice->finished && (every || voice->channel == channel)) {
            bool playing = voice->follows == 0 && voice->delay == 0;
            if (fade > 0 && voice->fade_gain > 0 && playing) {
                voice->stopping = 1;
                voice->fade_step = -1.0 / (fade * sound_rate);
            } else {
                voice->finished = 1;
            }
        }
    }
}

// Moves the volume, pitch and pan (each unless -1, or 2 for the pan) of the
// voices on `channel` (all of them with `every`) to new ones over `glide`
// seconds.
static void sound_tune(int channel, int every, double volume, double pitch, double pan,
                       double glide) {
    int64_t frames = (int64_t)(glide * sound_rate + 0.5);
    if (frames < 1) {
        frames = 1;
    }
    for (int number = 0; number < sound_voice_count; number++) {
        SoundVoice *voice = sound_voices[number];
        if (voice->finished || !(every || voice->channel == channel)) {
            continue;
        }
        // What an earlier glide had left to do is done over this one.
        double left = (double)voice->glide;
        double to_volume = volume >= 0 ? volume : voice->volume + left * voice->volume_step;
        double to_pitch = pitch >= 0 ? sound_pitch(pitch) : voice->pitch + left * voice->pitch_step;
        double to_pan = pan <= 1 ? (pan < -1 ? -1 : pan) : voice->pan + left * voice->pan_step;
        voice->volume_step = (to_volume - voice->volume) / (double)frames;
        voice->pitch_step = (to_pitch - voice->pitch) / (double)frames;
        voice->pan_step = (to_pan - voice->pan) / (double)frames;
        voice->glide = frames;
    }
}

// When a sound starts (`when` of `play` and `queue`).
enum { SOUND_NOW = 0, SOUND_AFTER = 1, SOUND_QUEUED = 2 };

static void sound_play(String *bytes, int channel, double volume, int loop, double pitch,
                       double pan, double fade, int when, double seconds) {
    SoundVoice found = {0};
    found.kind = (int)destrier_sound_kind(bytes);
    if (found.kind == 1) {
        if (!sound_open_wav(&found, bytes)) {
            fprintf(stderr, "sound: cannot play a WAV file of this kind (PCM or 32-bit floats only)\n");
            return;
        }
    } else if (found.kind == 2) {
        int problem = 0;
        found.vorbis =
            stb_vorbis_open_memory((const unsigned char *)bytes->bytes, (int)bytes->length, &problem, NULL);
        if (found.vorbis == NULL) {
            fprintf(stderr, "sound: cannot read an Ogg Vorbis file (stb_vorbis error %d)\n", problem);
            return;
        }
        found.rate = (double)stb_vorbis_get_info(found.vorbis).sample_rate;
    } else {
        fprintf(stderr, "sound: cannot play a file that is neither WAV nor Ogg Vorbis\n");
        return;
    }
    int64_t delay = 0;
    uint64_t follows = 0;
    if (when == SOUND_AFTER) {
        // From the start of the channel's last sound, or from now.
        int64_t from = channel >= 0 && sound_channels[channel].started >= 0
                           ? sound_channels[channel].started
                           : sound_clock;
        int64_t wait = seconds > 0 ? (int64_t)(seconds * sound_rate + 0.5) : 0;
        delay = from + wait > sound_clock ? from + wait - sound_clock : 0;
        for (int number = 0; channel >= 0 && number < sound_voice_count; number++) {
            SoundVoice *voice = sound_voices[number];
            if (!voice->finished && voice->follows != 0 &&
                voice->order == sound_channels[channel].last) {
                // Its last sound waits for another to end: so does this one.
                follows = voice->follows;
                delay = voice->delay + wait;
            }
        }
        // What plays there goes on to its own end, but for a loop, which
        // has none.
        for (int number = 0; channel >= 0 && number < sound_voice_count; number++) {
            SoundVoice *voice = sound_voices[number];
            if (!voice->finished && voice->channel == channel && voice->loop &&
                follows == 0 && voice->follows == 0 && voice->cut < 0) {
                voice->cut = delay > voice->delay ? delay - voice->delay : 0;
                voice->cut_fade = fade;
            }
        }
    } else if (when == SOUND_QUEUED && channel >= 0) {
        for (int number = 0; number < sound_voice_count; number++) {
            SoundVoice *voice = sound_voices[number];
            if (!voice->finished && !voice->stopping && voice->channel == channel &&
                voice->order == sound_channels[channel].last) {
                // A loop ends with the time it is playing.
                voice->loop = 0;
                follows = voice->order;
            }
        }
    } else if (channel >= 0) {
        sound_stop_channel(channel, 0, fade);
    }
    if (follows == 0 && delay == 0) {
        sound_make_place();
    }
    sound_collect();
    if (sound_voice_count == sound_voice_room) {
        sound_voice_room = sound_voice_room == 0 ? 8 : 2 * sound_voice_room;
        sound_voices =
            realloc(sound_voices, sizeof(SoundVoice *) * (size_t)sound_voice_room);
    }
    sound_frame(&found, 0, &found.opening[0], &found.opening[1]);
    destrier_retain(bytes);
    found.bytes = bytes;
    found.channel = channel;
    found.volume = volume < 0 ? 0 : volume;
    found.pitch = sound_pitch(pitch);
    found.pan = pan < -1 ? -1 : pan > 1 ? 1 : pan;
    found.fade_gain = fade > 0 ? 0.0 : 1.0;
    found.fade_step = fade > 0 ? 1.0 / (fade * sound_rate) : 0.0;
    found.loop = loop;
    found.order = ++sound_order;
    found.delay = delay;
    found.follows = follows;
    found.cut = -1;
    if (channel >= 0) {
        if (follows == 0) {
            sound_channels[channel].started = sound_clock + delay;
        }
        sound_channels[channel].last = found.order;
    }
    SoundVoice *voice = realloc(NULL, sizeof found);
    *voice = found;
    sound_voices[sound_voice_count++] = voice;
}

#ifndef DESTRIER_WEB

#ifndef DESTRIER_WINDOWS
#include <dlfcn.h>
#endif

static FILE *sound_capture_file = NULL;
static int64_t sound_captured = 0;

// The WAV header of the capture, its sizes as far as written.
static void sound_capture_header(void) {
    unsigned char header[44];
    uint32_t data = (uint32_t)(sound_captured * 8);
    memcpy(header, "RIFF", 4);
    uint32_t values[] = {36 + data};
    memcpy(header + 4, values, 4);
    memcpy(header + 8, "WAVEfmt ", 8);
    uint32_t format_size = 16;
    memcpy(header + 16, &format_size, 4);
    uint16_t format = 3, channels = 2, block = 8, bits = 32;
    uint32_t rate = (uint32_t)sound_rate, per_second = (uint32_t)sound_rate * 8;
    memcpy(header + 20, &format, 2);
    memcpy(header + 22, &channels, 2);
    memcpy(header + 24, &rate, 4);
    memcpy(header + 28, &per_second, 4);
    memcpy(header + 32, &block, 2);
    memcpy(header + 34, &bits, 2);
    memcpy(header + 36, "data", 4);
    memcpy(header + 40, &data, 4);
    fseek(sound_capture_file, 0, SEEK_SET);
    fwrite(header, 1, sizeof header, sound_capture_file);
    fseek(sound_capture_file, 0, SEEK_END);
}

static void sound_capture_end(void) {
    if (sound_capture_file != NULL) {
        sound_capture_header();
        fclose(sound_capture_file);
        sound_capture_file = NULL;
    }
}

// Mixes `frames` frames into the capture. Under the lock.
static void sound_capture(int64_t frames) {
    while (frames > 0) {
        int piece = frames < SOUND_MIX ? (int)frames : SOUND_MIX;
        sound_mix_into(sound_mixed, piece);
        fwrite(sound_mixed, sizeof(float), 2 * (size_t)piece, sound_capture_file);
        sound_captured += piece;
        frames -= piece;
    }
}

// Whether an app is hidden (graphics.c): sounds wait, silent, until it is
// shown again.
static bool sound_paused = false;

static void sound_pause(bool paused) {
    pthread_mutex_lock(&sound_lock);
    sound_paused = paused;
    pthread_mutex_unlock(&sound_lock);
}

// An app's frame of `seconds`, captured (graphics.c).
static void sound_advance(double seconds) {
    pthread_mutex_lock(&sound_lock);
    if (sound_capture_file != NULL) {
        sound_capture((int64_t)(seconds * sound_rate + 0.5));
    }
    pthread_mutex_unlock(&sound_lock);
}

typedef struct SDLSoundSpec {
    int format;
    int channels;
    int freq;
} SDLSoundSpec;

static struct {
    bool (*InitSubSystem)(uint32_t flags);
    const char *(*GetError)(void);
    void *(*OpenAudioDeviceStream)(uint32_t device, const SDLSoundSpec *spec,
                                   void (*callback)(void *, void *, int, int), void *data);
    bool (*PutAudioStreamData)(void *stream, const void *buffer, int length);
    bool (*ResumeAudioStreamDevice)(void *stream);
    bool (*SetHint)(const char *name, const char *value);  // NULL when missing
} sound_sdl;

// What sound is to the app (`sound_role`), as SDL's hint for iOS says it:
// read as the speakers open, and again each time SDL's devices change.
static const char *sound_category = NULL;

// SDL asks for `wanted` more bytes, on its own thread.
static void sound_feed(void *data, void *stream, int wanted, int total) {
    (void)data;
    (void)total;
    static float mixed[2 * SOUND_MIX];
    pthread_mutex_lock(&sound_lock);
    int frames = wanted / 8;
    while (frames > 0) {
        int piece = frames < SOUND_MIX ? frames : SOUND_MIX;
        if (sound_paused) {
            memset(mixed, 0, sizeof(float) * 2 * (size_t)piece);
        } else {
            sound_mix_into(mixed, piece);
        }
        sound_sdl.PutAudioStreamData(stream, mixed, piece * 8);
        frames -= piece;
    }
    pthread_mutex_unlock(&sound_lock);
}

// Opens SDL3 as graphics.c does: first in DESTRIER_GRAPHICS_LIBRARIES's
// folders, then beside the program, then where the system looks.
static void *sound_open_sdl(void) {
    static const char *const names[] = {"libSDL3.so.0", "libSDL3.so", "libSDL3.0.dylib",
                                        "libSDL3.dylib", "SDL3.dll", "SDL3.framework/SDL3", NULL};
    char folders[4096] = "";
    const char *listed = getenv("DESTRIER_GRAPHICS_LIBRARIES");
    if (listed != NULL) {
        snprintf(folders, sizeof folders, "%s", listed);
    }
    program_library_folders(folders, sizeof folders);
    char path[4096];
    for (const char *const *name = names; *name != NULL; name++) {
        const char *folder = folders;
        while (*folder != '\0') {
            const char *end = strchr(folder, DESTRIER_LIST_SEPARATOR[0]);
            size_t size = end != NULL ? (size_t)(end - folder) : strlen(folder);
            if (size > 0) {
                snprintf(path, sizeof path, "%.*s/%s", (int)size, folder, *name);
                void *library = dlopen(path, RTLD_NOW | RTLD_LOCAL);
                if (library != NULL) {
                    return library;
                }
            }
            folder += size;
            if (*folder == DESTRIER_LIST_SEPARATOR[0]) {
                folder++;
            }
        }
    }
    for (const char *const *name = names; *name != NULL; name++) {
        void *library = dlopen(*name, RTLD_NOW | RTLD_LOCAL);
        if (library != NULL) {
            return library;
        }
    }
    return NULL;
}

// Why nothing can be heard; written on standard error unless the program
// asked (`ready`), which then says it itself. Under the lock, or before
// another thread runs.
static char sound_problem[512];
static bool sound_asked = false;

static void sound_fails(const char *format, const char *detail) {
    snprintf(sound_problem, sizeof sound_problem, format, detail);
    if (!sound_asked) {
        fprintf(stderr, "sound: %s\n", sound_problem);
    }
}

// SDL's audio, on the thread of the first sound: 1 when it is there.
static int sound_load_sdl(void) {
    void *library = sound_open_sdl();
    if (library == NULL) {
        sound_fails("cannot load SDL3 (libSDL3): install it" DESTRIER_BREW("sdl3") ", or set "
                    "DESTRIER_GRAPHICS_LIBRARIES to the folder that holds it%s", "");
        return 0;
    }
    *(void **)&sound_sdl.InitSubSystem = dlsym(library, "SDL_InitSubSystem");
    *(void **)&sound_sdl.GetError = dlsym(library, "SDL_GetError");
    *(void **)&sound_sdl.OpenAudioDeviceStream = dlsym(library, "SDL_OpenAudioDeviceStream");
    *(void **)&sound_sdl.PutAudioStreamData = dlsym(library, "SDL_PutAudioStreamData");
    *(void **)&sound_sdl.ResumeAudioStreamDevice = dlsym(library, "SDL_ResumeAudioStreamDevice");
    if (sound_sdl.InitSubSystem == NULL || sound_sdl.GetError == NULL ||
        sound_sdl.OpenAudioDeviceStream == NULL || sound_sdl.PutAudioStreamData == NULL ||
        sound_sdl.ResumeAudioStreamDevice == NULL) {
        sound_fails("this SDL3 lacks its audio functions%s", "");
        return 0;
    }
    *(void **)&sound_sdl.SetHint = dlsym(library, "SDL_SetHint");
    if (sound_category != NULL && sound_sdl.SetHint != NULL) {
        sound_sdl.SetHint("SDL_AUDIO_CATEGORY", sound_category);
    }
    if (!sound_sdl.InitSubSystem(0x10u /* SDL_INIT_AUDIO */)) {
        sound_fails("cannot use the speakers: %s", sound_sdl.GetError());
        return 0;
    }
    return 1;
}

// Opens the speakers, on a thread of its own (sound_start), without the
// mixer's lock: SDL's device asks for samples (sound_feed) as it starts. 1
// when they play.
static int sound_open_speakers(void) {
    SDLSoundSpec spec = {0x8120 /* SDL_AUDIO_F32LE */, 2, (int)sound_rate};
    void *stream =
        sound_sdl.OpenAudioDeviceStream(0xFFFFFFFFu /* default playback */, &spec, sound_feed, NULL);
    if (stream == NULL || !sound_sdl.ResumeAudioStreamDevice(stream)) {
        sound_fails("cannot open the speakers: %s", sound_sdl.GetError());
        return 0;
    }
    return 1;
}

static void *sound_open_thread(void *data) {
    (void)data;
    int opened = sound_open_speakers();
    pthread_mutex_lock(&sound_lock);
    sound_state = opened ? 1 : -1;
    if (!opened) {
        // The sounds given meanwhile never play: none is waited for.
        for (int number = 0; number < sound_voice_count; number++) {
            sound_voices[number]->finished = 1;
        }
    }
    pthread_mutex_unlock(&sound_lock);
    return NULL;
}

// The speakers, the first time a sound plays: 1 when sounds can play.
// Under the lock. The speakers open on a thread of their own, as the
// system may take seconds to start them (the iOS simulator some 20 on a
// Mac, issue #277): the app's window, whose thread gives the first sound,
// keeps drawing. Sounds given meanwhile wait in the mixer and play once
// they are open.
static int sound_start(void) {
    if (sound_state != 0) {
        return sound_state > 0;
    }
    sound_state = -1;
    const char *capture = getenv("DESTRIER_SOUND_CAPTURE");
    if (capture != NULL && capture[0] != '\0') {
        sound_capture_file = fopen(capture, "wb");
        if (sound_capture_file == NULL) {
            sound_fails("cannot write %s", capture);
            return 0;
        }
        sound_capture_header();
        atexit(sound_capture_end);
        sound_state = 1;
        return 1;
    }
    // An app drawn off screen for a test makes no sound.
    const char *graphics = getenv("DESTRIER_GRAPHICS_CAPTURE");
    if (graphics != NULL && graphics[0] != '\0') {
        snprintf(sound_problem, sizeof sound_problem, "the app is drawn off screen, without sound");
        return 0;
    }
    if (!sound_load_sdl()) {
        return 0;
    }
    pthread_t thread;
    pthread_attr_t attributes;
    pthread_attr_init(&attributes);
    pthread_attr_setdetachstate(&attributes, PTHREAD_CREATE_DETACHED);
    int made = pthread_create(&thread, &attributes, sound_open_thread, NULL);
    pthread_attr_destroy(&attributes);
    if (made != 0) {
        sound_fails("cannot start the speakers' thread%s", "");
        return 0;
    }
    // Starting: sounds are kept for when they are open.
    sound_state = 2;
    return 1;
}

#else

// In a page the speakers are Web Audio's: always there, started by the
// script after a click or a key.
static int sound_start(void) {
    sound_state = 1;
    return 1;
}

// Sets the output's rate (Web Audio's), before the first mix.
__attribute__((export_name("destrier_sound_rate"))) void destrier_sound_rate(double rate) {
    if (rate > 0) {
        sound_rate = rate;
    }
}

// The next `frames` frames (at most 4096), stereo and interleaved.
__attribute__((export_name("destrier_sound_mix"))) float *destrier_sound_mix(int32_t frames) {
    if (frames > SOUND_MIX) {
        frames = SOUND_MIX;
    }
    sound_mix_into(sound_mixed, frames < 0 ? 0 : frames);
    return sound_mixed;
}

// Moves the mixer's clock on by the seconds nothing was mixed for.
__attribute__((export_name("destrier_sound_skip"))) void destrier_sound_skip(double seconds) {
    sound_clock += (int64_t)(seconds * sound_rate + 0.5);
}

// How many sounds are playing: the script asks for samples only then.
__attribute__((export_name("destrier_sound_playing"))) int32_t destrier_sound_playing(void) {
    int32_t count = 0;
    for (int number = 0; number < sound_voice_count; number++) {
        count += !sound_voices[number]->finished;
    }
    return count;
}

#endif

#ifdef DESTRIER_WEB
// (Natively, in microphone.c.) A page cannot wait for the person.
String *destrier_sound_record(double seconds) {
    (void)seconds;
    static const char message[] = "a page records with the `record` command of `ui`";
    return destrier_string_new(message, sizeof message - 1);
}
#endif

// Opens the speakers, waiting until they are: "" when sounds can be heard,
// else why not (`ready`).
String *destrier_sound_ready(void) {
#ifdef DESTRIER_WEB
    return destrier_string_new("", 0);
#else
    pthread_mutex_lock(&sound_lock);
    sound_asked = true;
    sound_start();
    while (sound_state == 2) {
        pthread_mutex_unlock(&sound_lock);
        struct timespec pause = {0, 5 * 1000 * 1000};
        nanosleep(&pause, NULL);
        pthread_mutex_lock(&sound_lock);
    }
    const char *problem = sound_state == 1 ? "" : sound_problem;
    String *text = destrier_string_new(problem, (int64_t)strlen(problem));
    pthread_mutex_unlock(&sound_lock);
    return text;
#endif
}

// Does a command: ten numbers (see library/sound.dst), the file of a sound
// to play (else NULL) and its channel. Under the lock.
static void sound_do(const double *at, String *file, String *channel_name) {
    int what = (int)at[0];
    if (what == 1) {
        if (file == NULL || !sound_start()) {
            return;
        }
        sound_play(file, sound_channel(channel_name, 1), at[3], at[4] != 0, at[5], at[6], at[7],
                   (int)at[8], at[9]);
    } else if (what == 2) {
        int channel = sound_channel(channel_name, 0);
        if (channel >= 0 || channel_name->length == 0) {
            sound_stop_channel(channel, channel_name->length == 0, at[7]);
        }
        sound_collect();
    } else if (what == 3) {
        double level = at[3] < 0 ? 0 : at[3];
        if (channel_name->length == 0) {
            sound_master = level;
        } else {
            int channel = sound_channel(channel_name, 1);
            if (channel >= 0) {
                sound_channels[channel].volume = level;
            }
        }
    } else if (what == 5) {
#ifndef DESTRIER_WEB
        // (In a page, `destrier.js` takes this one.)
        sound_category = at[3] == 1 ? "playback" : "ambient";
        if (sound_sdl.SetHint != NULL) {
            sound_sdl.SetHint("SDL_AUDIO_CATEGORY", sound_category);
        }
#endif
    } else if (what == 4) {
        int channel = sound_channel(channel_name, 0);
        if (channel >= 0 || channel_name->length == 0) {
            sound_tune(channel, channel_name->length == 0, at[3], at[5], at[6], at[7]);
        }
    }
}

#ifdef DESTRIER_WEB
// Offers a command to the script, which gives it to the mixer of the sound's
// own thread (an AudioWorklet, which runs this file in another copy of the
// program) once that one plays: 0 when this mixer is to do it.
DESTRIER_WEB_IMPORT("sound_given")
int32_t destrier_web_sound_given(const double *numbers, const char *file, int32_t file_length,
                                 const char *name, int32_t name_length);

// In that copy: does a command given by the script, in bytes from
// `destrier_page_buffer` (freed here): the numbers, the file, the channel.
__attribute__((export_name("destrier_sound_do"))) void
destrier_sound_do(char *bytes, int32_t file_length, int32_t name_length) {
    double numbers[10];
    memcpy(numbers, bytes, sizeof numbers);
    const char *file_bytes = bytes + sizeof numbers;
    String *file = file_length < 0 ? NULL : destrier_string_new(file_bytes, file_length);
    String *name =
        destrier_string_new(file_bytes + (file_length < 0 ? 0 : file_length), name_length);
    sound_collect();
    sound_do(numbers, file, name);
    if (file != NULL) {
        destrier_release(file);
    }
    destrier_release(name);
    free(bytes);
}
#endif

void destrier_sound_run(List *numbers, List *files, List *names) {
    const double *numbers_at = (const double *)numbers->data;
    String **file_items = (String **)files->data;
    String **name_items = (String **)names->data;
    pthread_mutex_lock(&sound_lock);
    sound_collect();
    for (int64_t index = 0; index + 10 <= numbers->length; index += 10) {
        const double *at = numbers_at + index;
        int64_t file_index = (int64_t)at[1];
        int64_t name = (int64_t)at[2];
        if (name < 0 || name >= names->length) {
            continue;
        }
        String *file =
            file_index < 0 || file_index >= files->length ? NULL : file_items[file_index];
#ifdef DESTRIER_WEB
        String *channel = name_items[name];
        if (destrier_web_sound_given(at, file == NULL ? NULL : file->bytes,
                                     file == NULL ? -1 : (int32_t)file->length, channel->bytes,
                                     (int32_t)channel->length)) {
            continue;
        }
#endif
        sound_do(at, file, name_items[name]);
    }
    pthread_mutex_unlock(&sound_lock);
}

// Whether a sound waited for (on `channel`; on -2, any that does not loop)
// is still playing. Under the lock.
static int sound_waiting(int channel) {
    for (int number = 0; number < sound_voice_count; number++) {
        SoundVoice *voice = sound_voices[number];
        if (!voice->finished &&
            (channel == -2 ? !voice->loop : voice->channel == channel)) {
            return 1;
        }
    }
    return 0;
}

void destrier_sound_wait(String *channel_name) {
#ifdef DESTRIER_WEB
    (void)channel_name;
#else
    pthread_mutex_lock(&sound_lock);
    int channel = channel_name->length == 0 ? -2 : sound_channel(channel_name, 0);
    if (channel == -1 || sound_state <= 0) {
        pthread_mutex_unlock(&sound_lock);
        return;
    }
    if (sound_capture_file != NULL) {
        // At most ten minutes of a sound that never ends.
        for (int64_t piece = 0; sound_waiting(channel) && piece < 600 * 60; piece++) {
            sound_capture((int64_t)(sound_rate / 60.0 + 0.5));
        }
        sound_collect();
        pthread_mutex_unlock(&sound_lock);
        return;
    }
    while (sound_waiting(channel)) {
        pthread_mutex_unlock(&sound_lock);
        struct timespec pause = {0, 10 * 1000 * 1000};
        nanosleep(&pause, NULL);
        pthread_mutex_lock(&sound_lock);
    }
    sound_collect();
    pthread_mutex_unlock(&sound_lock);
#endif
}

// Ends every sound: at the program's end (the files still playing are not
// leaks), and in a page once another mixer plays them.
#ifdef DESTRIER_WEB
__attribute__((export_name("destrier_sound_clear"))) void destrier_sound_clear(void) {
#else
static void sound_clear(void) {
#endif
    pthread_mutex_lock(&sound_lock);
    for (int number = 0; number < sound_voice_count; number++) {
        sound_voices[number]->finished = 1;
    }
    sound_collect();
    pthread_mutex_unlock(&sound_lock);
}


#include "stb_vorbis.h"

#endif
