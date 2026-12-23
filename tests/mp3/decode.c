// Decodes an MP3 file (argument 1) with minimp3 (public domain, CC0), or an
// Ogg file with stb_vorbis, into 32-bit floats (argument 2), for
// tests/sound.rs: leaves out an MP3's first frame, which holds no sound, and
// prints the rate, the channels and how many frames could not be read.
#define MINIMP3_IMPLEMENTATION
#define MINIMP3_FLOAT_OUTPUT
#include "minimp3.h"
#include <stdio.h>
// (Both have a function of this name.)
#define get_bits vorbis_get_bits
#include "../../runtime/stb/stb_vorbis.h"
#undef get_bits

static int ogg(const unsigned char *bytes, int length, FILE *out) {
    int problem = 0;
    stb_vorbis *file = stb_vorbis_open_memory(bytes, length, &problem, NULL);
    if (file == NULL) {
        return 2;
    }
    stb_vorbis_info info = stb_vorbis_get_info(file);
    static float samples[4096];
    int got;
    while ((got = stb_vorbis_get_samples_float_interleaved(file, info.channels, samples, 4096)) > 0) {
        fwrite(samples, sizeof *samples, (size_t)(got * info.channels), out);
    }
    printf("%d %d %d\n", info.sample_rate, info.channels, stb_vorbis_get_error(file));
    return fclose(out);
}

int main(int count, char **arguments) {
    if (count != 3) {
        return 2;
    }
    FILE *in = fopen(arguments[1], "rb"), *out = fopen(arguments[2], "wb");
    if (in == NULL || out == NULL) {
        return 2;
    }
    static unsigned char bytes[1 << 22];
    int length = (int)fread(bytes, 1, sizeof bytes, in), at = 0, frames = 0, bad = 0;
    if (length > 4 && memcmp(bytes, "OggS", 4) == 0) {
        return ogg(bytes, length, out);
    }
    static mp3dec_t decoder;
    mp3dec_init(&decoder);
    mp3dec_frame_info_t info = {0};
    int rate = 0, channels = 0;
    while (at < length) {
        static float samples[MINIMP3_MAX_SAMPLES_PER_FRAME];
        int got = mp3dec_decode_frame(&decoder, bytes + at, length - at, samples, &info);
        if (info.frame_bytes == 0) {
            bad++;
            break;
        }
        at += info.frame_bytes;
        if (frames++ > 0) {
            bad += got == 0;
            rate = info.hz;
            channels = info.channels;
            fwrite(samples, sizeof *samples, (size_t)(got * info.channels), out);
        }
    }
    printf("%d %d %d\n", rate, channels, bad);
    return fclose(out);
}
