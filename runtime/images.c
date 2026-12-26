// The `images` module: PNG, JPEG, WebP and GIF images read, resized and
// written again (a GIF as another kind), for thumbnails of uploads. Included at the end of runtime.c when the
// program calls `image_run`.
//
// stb_image decodes (graphics.c already has it when the program draws too),
// stb_image_write encodes; libwebp (runtime/webp, in the bundled libraries)
// does both for WebP. Resizing is separable: an area average when an
// axis gets smaller (each new pixel is the mean of what it covers), linear
// interpolation when it gets larger, on premultiplied alpha so transparent
// edges don't darken. The EXIF orientation of a JPEG or a WebP is applied first, so a
// phone's photo comes out upright.

#ifndef DESTRIER_GRAPHICS
#define STB_IMAGE_IMPLEMENTATION
#define STB_IMAGE_STATIC
#define STBI_ONLY_PNG
#define STBI_ONLY_JPEG
#define STBI_ONLY_GIF
#define STBI_NO_STDIO
#define STBI_NO_THREAD_LOCALS
#define STBI_NO_SIMD
#define STBI_ASSERT(x) ((void)0)
#include "stb_image.h"
#endif

#define STB_IMAGE_WRITE_IMPLEMENTATION
#define STB_IMAGE_WRITE_STATIC
#define STBI_WRITE_NO_STDIO
#define STBIW_ASSERT(x) ((void)0)
#include "stb_image_write.h"

// The largest image read, in pixels (8192 x 8192): a bigger one is refused
// rather than taking gigabytes.
#define IMAGES_MAX_PIXELS (8192LL * 8192LL)

typedef struct {
    unsigned char *bytes;
    size_t length;
    size_t capacity;
    bool failed;
} ImageOut;

static void image_out_write(void *context, void *data, int size) {
    ImageOut *out = context;
    if (out->failed || size <= 0) {
        return;
    }
    if (out->length + (size_t)size > out->capacity) {
        size_t capacity = out->capacity == 0 ? 65536 : out->capacity;
        while (capacity < out->length + (size_t)size) {
            capacity *= 2;
        }
        unsigned char *grown = realloc(out->bytes, capacity);
        if (grown == NULL) {
            out->failed = true;
            return;
        }
        out->bytes = grown;
        out->capacity = capacity;
    }
    memcpy(out->bytes + out->length, data, (size_t)size);
    out->length += (size_t)size;
}

// The kind of image `bytes` hold, from their first bytes: "png", "jpeg",
// "gif", "webp" or "" for none of these.
static const char *image_kind_of(const unsigned char *bytes, size_t length) {
    if (length >= 8 && memcmp(bytes, "\x89PNG\r\n\x1a\n", 8) == 0) {
        return "png";
    }
    if (length >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF) {
        return "jpeg";
    }
    if (length >= 6 && (memcmp(bytes, "GIF87a", 6) == 0 || memcmp(bytes, "GIF89a", 6) == 0)) {
        return "gif";
    }
    if (length >= 12 && memcmp(bytes, "RIFF", 4) == 0 && memcmp(bytes + 8, "WEBP", 4) == 0) {
        return "webp";
    }
    if (length >= 12 && memcmp(bytes + 4, "ftypavif", 8) == 0) {
        return "avif";
    }
    return "";
}

// What is used of libwebp, as its webp/decode.h and webp/encode.h have it.
int WebPGetInfo(const uint8_t *data, size_t size, int *width, int *height);
uint8_t *WebPDecodeRGBAInto(const uint8_t *data, size_t size, uint8_t *out, size_t out_size,
                            int stride);
size_t WebPEncodeRGBA(const uint8_t *rgba, int width, int height, int stride, float quality,
                      uint8_t **out);
void WebPFree(void *pointer);

static uint32_t image_little(const unsigned char *bytes, int count) {
    uint32_t value = 0;
    for (int index = 0; index < count; index++) {
        value |= (uint32_t)bytes[index] << (8 * index);
    }
    return value;
}

// The first part named `name` of a WebP file (its content, and how long it is
// in `size`); NULL without one.
static const unsigned char *image_webp_part(const unsigned char *bytes, size_t length,
                                            const char *name, size_t *size) {
    size_t at = 12;
    while (at + 8 <= length) {
        size_t long_as = image_little(bytes + at + 4, 4);
        if (long_as > length - at - 8) {
            return NULL;
        }
        if (memcmp(bytes + at, name, 4) == 0) {
            *size = long_as;
            return bytes + at + 8;
        }
        at += 8 + long_as + (long_as & 1);
    }
    return NULL;
}

// A WebP image's pixels (RGBA, to be freed), `width` x `height` as its header
// says. Of an animation, its first picture, where it goes on the canvas.
static unsigned char *image_webp_pixels(const unsigned char *bytes, size_t length, int width,
                                        int height) {
    size_t stride = (size_t)width * 4;
    unsigned char *pixels = calloc((size_t)height, stride);
    if (pixels == NULL) {
        return NULL;
    }
    size_t size = 0;
    const unsigned char *frame = image_webp_part(bytes, length, "ANMF", &size);
    unsigned char *at = pixels;
    if (frame != NULL) {
        int found_width = 0;
        int found_height = 0;
        if (size < 16 || !WebPGetInfo(frame + 16, size - 16, &found_width, &found_height)) {
            free(pixels);
            return NULL;
        }
        size_t x = (size_t)image_little(frame, 3) * 2;
        size_t y = (size_t)image_little(frame + 3, 3) * 2;
        if (x + (size_t)found_width > (size_t)width || y + (size_t)found_height > (size_t)height) {
            free(pixels);
            return NULL;
        }
        at += y * stride + x * 4;
        bytes = frame + 16;
        length = size - 16;
    }
    if (WebPDecodeRGBAInto(bytes, length, at, (size_t)height * stride - (size_t)(at - pixels),
                           (int)stride) == NULL) {
        free(pixels);
        return NULL;
    }
    return pixels;
}

// The orientation (1 to 8) that EXIF data (a TIFF file's start) of `room`
// bytes gives; 1 when it gives none.
static int image_exif_orientation(const unsigned char *tiff, size_t room) {
    if (room < 8) {
        return 1;
    }
    bool little = tiff[0] == 'I';
#define IMAGE_U16(p) (little ? (unsigned)((p)[0] | ((p)[1] << 8)) : (unsigned)(((p)[0] << 8) | (p)[1]))
#define IMAGE_U32(p) (little ? ((size_t)(p)[0] | ((size_t)(p)[1] << 8) | ((size_t)(p)[2] << 16) | ((size_t)(p)[3] << 24)) \
                             : (((size_t)(p)[0] << 24) | ((size_t)(p)[1] << 16) | ((size_t)(p)[2] << 8) | (size_t)(p)[3]))
    size_t first = IMAGE_U32(tiff + 4);
    if (first + 2 > room) {
        return 1;
    }
    unsigned count = IMAGE_U16(tiff + first);
    for (unsigned entry = 0; entry < count; entry++) {
        size_t place = first + 2 + (size_t)entry * 12;
        if (place + 12 > room) {
            break;
        }
        if (IMAGE_U16(tiff + place) == 0x0112) {
            unsigned value = IMAGE_U16(tiff + place + 8);
            return value >= 1 && value <= 8 ? (int)value : 1;
        }
    }
#undef IMAGE_U16
#undef IMAGE_U32
    return 1;
}

// A JPEG's EXIF orientation (1 to 8; 1 when it has none).
static int image_orientation(const unsigned char *bytes, size_t length) {
    size_t at = 2;
    while (at + 4 <= length && bytes[at] == 0xFF) {
        unsigned char marker = bytes[at + 1];
        size_t size = ((size_t)bytes[at + 2] << 8) | bytes[at + 3];
        if (marker == 0xDA || marker == 0xD9 || size < 2) {
            break;
        }
        if (marker == 0xE1 && at + 2 + size <= length && size >= 16 &&
            memcmp(bytes + at + 4, "Exif\0\0", 6) == 0) {
            return image_exif_orientation(bytes + at + 10, size - 8);
        }
        at += 2 + size;
    }
    return 1;
}

// A WebP's EXIF orientation. (Some programs write the EXIF part as a JPEG has
// it, with "Exif" in front.)
static int image_webp_orientation(const unsigned char *bytes, size_t length) {
    size_t size = 0;
    const unsigned char *exif = image_webp_part(bytes, length, "EXIF", &size);
    if (exif == NULL) {
        return 1;
    }
    if (size > 6 && memcmp(exif, "Exif\0\0", 6) == 0) {
        return image_exif_orientation(exif + 6, size - 6);
    }
    return image_exif_orientation(exif, size);
}

// `pixels` (RGBA, `*width` x `*height`) turned upright for EXIF
// `orientation`; the width and height swap for 5 to 8. NULL when out of
// memory.
static unsigned char *image_upright(unsigned char *pixels, int *width, int *height, int orientation) {
    if (orientation <= 1) {
        return pixels;
    }
    int w = *width;
    int h = *height;
    bool swap = orientation >= 5;
    int out_w = swap ? h : w;
    int out_h = swap ? w : h;
    unsigned char *out = malloc((size_t)out_w * (size_t)out_h * 4);
    if (out == NULL) {
        return NULL;
    }
    for (int y = 0; y < h; y++) {
        for (int x = 0; x < w; x++) {
            int nx;
            int ny;
            switch (orientation) {
            case 2: nx = w - 1 - x; ny = y; break;
            case 3: nx = w - 1 - x; ny = h - 1 - y; break;
            case 4: nx = x; ny = h - 1 - y; break;
            case 5: nx = y; ny = x; break;
            case 6: nx = h - 1 - y; ny = x; break;
            case 7: nx = h - 1 - y; ny = w - 1 - x; break;
            default: nx = y; ny = w - 1 - x; break;
            }
            memcpy(out + ((size_t)ny * (size_t)out_w + (size_t)nx) * 4,
                   pixels + ((size_t)y * (size_t)w + (size_t)x) * 4, 4);
        }
    }
    *width = out_w;
    *height = out_h;
    return out;
}

// One axis resized: `count` lines of `from` samples (each `stride` floats
// apart, 4 channels) into `to` samples. Area average when shrinking,
// linear when growing.
static void image_resample(const float *source, float *target, int from, int to, int count,
                           size_t source_step, size_t source_line, size_t target_step,
                           size_t target_line) {
    double scale = (double)from / (double)to;
    for (int line = 0; line < count; line++) {
        const float *in = source + (size_t)line * source_line;
        float *out = target + (size_t)line * target_line;
        for (int i = 0; i < to; i++) {
            float sum[4] = {0, 0, 0, 0};
            if (to < from) {
                double start = i * scale;
                double end = start + scale;
                int first = (int)start;
                double total = 0;
                for (int j = first; j < from && j < end; j++) {
                    double low = j < start ? start : j;
                    double high = j + 1 > end ? end : j + 1;
                    double weight = high - low;
                    if (weight <= 0) {
                        continue;
                    }
                    const float *pixel = in + (size_t)j * source_step;
                    for (int c = 0; c < 4; c++) {
                        sum[c] += (float)(pixel[c] * weight);
                    }
                    total += weight;
                }
                for (int c = 0; c < 4; c++) {
                    sum[c] = total > 0 ? (float)(sum[c] / total) : 0;
                }
            } else {
                double center = (i + 0.5) * scale - 0.5;
                if (center < 0) {
                    center = 0;
                }
                int left = (int)center;
                if (left > from - 1) {
                    left = from - 1;
                }
                int right = left + 1 < from ? left + 1 : left;
                float part = (float)(center - left);
                const float *a = in + (size_t)left * source_step;
                const float *b = in + (size_t)right * source_step;
                for (int c = 0; c < 4; c++) {
                    sum[c] = a[c] + (b[c] - a[c]) * part;
                }
            }
            memcpy(out + (size_t)i * target_step, sum, sizeof sum);
        }
    }
}

// RGBA `pixels` (`width` x `height`) cut to the area at (`cut_x`, `cut_y`)
// of `cut_w` x `cut_h` and resized to `to_w` x `to_h`. NULL when out of
// memory.
static unsigned char *image_resize(const unsigned char *pixels, int width, int cut_x, int cut_y,
                                   int cut_w, int cut_h, int to_w, int to_h) {
    float *cut = malloc((size_t)cut_w * (size_t)cut_h * 4 * sizeof(float));
    float *across = malloc((size_t)to_w * (size_t)cut_h * 4 * sizeof(float));
    float *done = malloc((size_t)to_w * (size_t)to_h * 4 * sizeof(float));
    unsigned char *out = malloc((size_t)to_w * (size_t)to_h * 4);
    if (cut == NULL || across == NULL || done == NULL || out == NULL) {
        free(cut);
        free(across);
        free(done);
        free(out);
        return NULL;
    }
    for (int y = 0; y < cut_h; y++) {
        for (int x = 0; x < cut_w; x++) {
            const unsigned char *pixel =
                pixels + ((size_t)(y + cut_y) * (size_t)width + (size_t)(x + cut_x)) * 4;
            float *into = cut + ((size_t)y * (size_t)cut_w + (size_t)x) * 4;
            float alpha = pixel[3] / 255.0f;
            into[0] = pixel[0] * alpha;
            into[1] = pixel[1] * alpha;
            into[2] = pixel[2] * alpha;
            into[3] = pixel[3];
        }
    }
    image_resample(cut, across, cut_w, to_w, cut_h, 4, (size_t)cut_w * 4, 4, (size_t)to_w * 4);
    image_resample(across, done, cut_h, to_h, to_w, (size_t)to_w * 4, 4, (size_t)to_w * 4, 4);
    for (size_t i = 0; i < (size_t)to_w * (size_t)to_h; i++) {
        float *pixel = done + i * 4;
        float alpha = pixel[3];
        for (int c = 0; c < 3; c++) {
            float value = alpha > 0.5f ? pixel[c] * 255.0f / alpha : 0;
            out[i * 4 + c] = (unsigned char)(value < 0 ? 0 : value > 255 ? 255 : value + 0.5f);
        }
        out[i * 4 + 3] = (unsigned char)(alpha < 0 ? 0 : alpha > 255 ? 255 : alpha + 0.5f);
    }
    free(cut);
    free(across);
    free(done);
    return out;
}

// The answer: "o" and the bytes, or "e" and a message.
static String *image_answer(const char *tag, const unsigned char *bytes, size_t length) {
    String *answer = destrier_allocate((int64_t)sizeof(String) + (int64_t)length + 2, NULL);
    answer->bytes[0] = tag[0];
    if (length > 0) {
        memcpy(answer->bytes + 1, bytes, length);
    }
    answer->length = (int64_t)length + 1;
    answer->bytes[answer->length] = '\0';
    return answer;
}

static String *image_failure(const char *message) {
    return image_answer("e", (const unsigned char *)message, strlen(message));
}

// The `images` module's one call. `request` is "info", or
// "resize <mode> <width> <height> <kind> <quality>" (kind "-" keeps the
// image's own) with mode "exact",
// "fit" (inside the box, never larger than the image) or "cover" (fills the
// box, the middle kept);
// "info" answers "o<width> <height> <kind>", turned upright.
String *destrier_image_run(String *request, String *data) {
    const unsigned char *bytes = (const unsigned char *)data->bytes;
    size_t length = (size_t)data->length;
    const char *kind = image_kind_of(bytes, length);
    if (kind[0] == '\0') {
        return image_failure("not a PNG, JPEG, WebP or GIF image");
    }
    bool webp = strcmp(kind, "webp") == 0;
    if (strcmp(kind, "avif") == 0) {
        char message[96];
        snprintf(message, sizeof message,
                 "%s images cannot be read here: only PNG, JPEG, WebP and GIF", kind);
        return image_failure(message);
    }
    int width = 0;
    int height = 0;
    int channels = 0;
    if (length > INT_MAX ||
        !(webp ? WebPGetInfo(bytes, length, &width, &height)
               : stbi_info_from_memory(bytes, (int)length, &width, &height, &channels))) {
        return image_failure("the image's data is damaged");
    }
    if (width <= 0 || height <= 0 || (long long)width * (long long)height > IMAGES_MAX_PIXELS) {
        return image_failure("the image is too large to read (more than 8192 x 8192 pixels)");
    }
    int orientation = webp                         ? image_webp_orientation(bytes, length)
                      : strcmp(kind, "jpeg") == 0 ? image_orientation(bytes, length)
                                                  : 1;
    if (strncmp(request->bytes, "info", 4) == 0) {
        char text[64];
        bool swap = orientation >= 5;
        int shown = snprintf(text, sizeof text, "%d %d %s", swap ? height : width,
                             swap ? width : height, kind);
        return image_answer("o", (const unsigned char *)text, (size_t)shown);
    }
    char mode[16] = "";
    char wanted_kind[16] = "";
    int box_w = 0;
    int box_h = 0;
    int quality = 85;
    // The kind is "-" to keep the image's own.
    if (sscanf(request->bytes, "resize %15s %d %d %15s %d", mode, &box_w, &box_h, wanted_kind,
               &quality) != 5) {
        return image_failure("an unknown image request");
    }
    if (strcmp(wanted_kind, "-") == 0) {
        wanted_kind[0] = '\0';
    }
    if (box_w <= 0 || box_h <= 0 || box_w > 16384 || box_h > 16384) {
        return image_failure("the width and height must be from 1 to 16384 pixels");
    }
    if (quality < 1 || quality > 100) {
        return image_failure("the quality must be from 1 to 100");
    }
    // A GIF is not written: its picture becomes a PNG.
    const char *own_kind = strcmp(kind, "gif") == 0 ? "png" : kind;
    const char *out_kind = wanted_kind[0] != '\0' ? wanted_kind : own_kind;
    if (strcmp(out_kind, "jpg") == 0) {
        out_kind = "jpeg";
    }
    if (strcmp(out_kind, "png") != 0 && strcmp(out_kind, "jpeg") != 0 &&
        strcmp(out_kind, "webp") != 0) {
        return image_failure("images are written as \"png\", \"jpeg\" or \"webp\"");
    }
    unsigned char *pixels =
        webp ? image_webp_pixels(bytes, length, width, height)
             : stbi_load_from_memory(bytes, (int)length, &width, &height, &channels, 4);
    if (pixels == NULL) {
        return image_failure("the image's data is damaged");
    }
    unsigned char *upright = image_upright(pixels, &width, &height, orientation);
    if (upright == NULL) {
        stbi_image_free(pixels);
        return image_failure("out of memory");
    }
    if (upright != pixels) {
        stbi_image_free(pixels);
    }
    // The area kept and the size it becomes.
    int cut_x = 0;
    int cut_y = 0;
    int cut_w = width;
    int cut_h = height;
    int to_w = box_w;
    int to_h = box_h;
    if (strcmp(mode, "fit") == 0) {
        double scale = fmin((double)box_w / width, (double)box_h / height);
        if (scale > 1) {
            scale = 1;
        }
        to_w = (int)fmax(1, round(width * scale));
        to_h = (int)fmax(1, round(height * scale));
    } else if (strcmp(mode, "cover") == 0) {
        double scale = fmax((double)box_w / width, (double)box_h / height);
        cut_w = (int)fmin(width, fmax(1, round(box_w / scale)));
        cut_h = (int)fmin(height, fmax(1, round(box_h / scale)));
        cut_x = (width - cut_w) / 2;
        cut_y = (height - cut_h) / 2;
    } else if (strcmp(mode, "exact") != 0) {
        free(upright);
        return image_failure("an unknown image request");
    }
    unsigned char *resized = upright;
    if (cut_x != 0 || cut_y != 0 || cut_w != width || cut_h != height || to_w != width ||
        to_h != height) {
        resized = image_resize(upright, width, cut_x, cut_y, cut_w, cut_h, to_w, to_h);
        if (upright == pixels) {
            stbi_image_free(pixels);
        } else {
            free(upright);
        }
        if (resized == NULL) {
            return image_failure("out of memory");
        }
    }
    ImageOut out = {0};
    int written;
    if (strcmp(out_kind, "png") == 0) {
        written = stbi_write_png_to_func(image_out_write, &out, to_w, to_h, 4, resized, to_w * 4);
    } else if (strcmp(out_kind, "webp") == 0) {
        if (to_w > 16383 || to_h > 16383) {
            free(resized);
            return image_failure("a WebP image is at most 16383 pixels wide and high");
        }
        uint8_t *encoded = NULL;
        size_t size = WebPEncodeRGBA(resized, to_w, to_h, to_w * 4, (float)quality, &encoded);
        free(resized);
        if (size == 0) {
            WebPFree(encoded);
            return image_failure("the image could not be written");
        }
        String *answer = image_answer("o", encoded, size);
        WebPFree(encoded);
        return answer;
    } else {
        // JPEG has no transparency: transparent parts become white.
        for (size_t i = 0; i < (size_t)to_w * (size_t)to_h; i++) {
            unsigned char *pixel = resized + i * 4;
            unsigned alpha = pixel[3];
            for (int c = 0; c < 3; c++) {
                pixel[c] = (unsigned char)((pixel[c] * alpha + 255 * (255 - alpha) + 127) / 255);
            }
            pixel[3] = 255;
        }
        written = stbi_write_jpg_to_func(image_out_write, &out, to_w, to_h, 4, resized, quality);
    }
    if (resized == pixels) {
        stbi_image_free(pixels);
    } else {
        free(resized);
    }
    if (!written || out.failed) {
        free(out.bytes);
        return image_failure("the image could not be written");
    }
    String *answer = image_answer("o", out.bytes, out.length);
    free(out.bytes);
    return answer;
}
