// The `graphics` module's runtime part: an app's window (or, in a page, its
// canvas), its events, and the drawing of the frames its `draw` gives.
//
// A frame crosses from Destrier as a flat `List<Float>`, a draw list (see
// `library/graphics.dst`, "The draw list"), with the images it draws as a
// `List<Bytes>` (PNG or JPEG files, given by `graphics_images`). The encoder
// below turns them into triangles, each vertex already in clip space, cut
// into segments drawn with or without depth (2D items and 3D scenes); 3D
// vertices also carry their place in the world and their normal, and are
// lit on the GPU by the lights of their scene (a block of uniforms per
// scene). Images are packed into one texture, the atlas, so that a frame's
// 2D items are one draw whatever they show. The encoder is the same in a
// native program and in a page; only the GPU part differs:
//
// - natively, SDL3 gives the window and its events and wgpu-native (the
//   `webgpu.h` API over Vulkan or Metal) draws. Both are loaded when the app
//   starts (dlopen), like libcurl for `http`, so a program that draws needs
//   them installed (or beside it) but `dst` does not link them;
// - in a page, `destrier.js` reads the vertices, the scenes' uniforms and the
//   atlas from the WebAssembly memory and draws them with the browser's
//   WebGPU.
//
// With DESTRIER_GRAPHICS_CAPTURE set to a path, a native app opens no window:
// it starts, runs DESTRIER_GRAPHICS_FRAMES frames (0 by default) of 1/60 s,
// draws the last one off screen and writes it there as a PNG, then stops.
// Tests use it, with a software GPU (Mesa's lavapipe) when there is none.

#ifndef DESTRIER_WEB
#include <dlfcn.h>
#include "webgpu/wgpu.h"
// wgpu-native's own functions have no proc types in its header.
typedef WGPUBool (*WGPUProcDevicePoll)(WGPUDevice device, WGPUBool wait,
                                       WGPUSubmissionIndex const *index);
#endif

#define STB_IMAGE_IMPLEMENTATION
#define STB_IMAGE_STATIC
#define STBI_ONLY_PNG
#define STBI_ONLY_JPEG
#define STBI_NO_STDIO
#define STBI_NO_THREAD_LOCALS
#define STBI_NO_SIMD
#define STBI_ASSERT(x) ((void)0)
#include "stb/stb_image.h"

#define CGLTF_IMPLEMENTATION
#include "stb/cgltf.h"

// ----- The encoder -------------------------------------------------------------

// What each item of a draw list starts with. A 2D transform is 6 numbers
// (a b c d e f: x' = a x + c y + e, y' = b x + d y + f, in logical pixels); a
// stroke is a color (4) and a width, drawn when the width is above 0; a
// material is a color (4), specular, shininess, emissive (0 or 1), an
// image's index (-1 for none) and the solid's number for clicks (-1 when it
// takes none); a model is 16 numbers, a 4 by 4 matrix by columns.
enum {
    GRAPHICS_CLEAR = 1,       // r g b a
    GRAPHICS_BEGIN_3D = 2,    // eye(3) target(3) up(3) fov near far ambient(3)
    GRAPHICS_END_3D = 3,
    GRAPHICS_POLYGON = 10,    // transform fill(4) stroke(5) count points(2 * count)
    GRAPHICS_RECTANGLE = 11,  // transform fill(4) stroke(5) x y width height radius
    GRAPHICS_ELLIPSE = 12,    // transform fill(4) stroke(5) x y radius_x radius_y
    GRAPHICS_SPRITE = 13,     // transform tint(4) image x y width height part(4)
    GRAPHICS_LINE = 14,       // transform color(4) width closed count points(2 * count)
    GRAPHICS_BOX = 20,        // model material(9) width height depth
    GRAPHICS_SPHERE = 21,     // model material(9) radius
    GRAPHICS_PLANE = 22,      // model material(9) width depth
    GRAPHICS_MESH = 23,       // model material(9) count points(3 * count) triangles indices(3 * triangles)
    GRAPHICS_MODEL = 24,      // model tint(4) file pick
    GRAPHICS_SUN = 30,        // direction(3) color(3) intensity
    GRAPHICS_LAMP = 31,       // model color(3) intensity range
    GRAPHICS_QUIT = 100,
    GRAPHICS_TITLE = 101,     // count bytes(count)
};

// Floats per vertex: the position in clip space (x y z w), the color (r g b
// a), the place in the atlas (u v), whether the atlas is used (0 or 1),
// whether the vertex ignores lights (emissive, and all of 2D), the normal
// (x y z), specular, the place in the world (x y z), shininess.
#define GRAPHICS_VERTEX_FLOATS 20

// A scene's uniforms (`View` in the shaders): the eye (x y z, then 1 for a
// lit 3D scene, 0 for 2D), the ambient light (r g b, then the number of
// lights), then up to GRAPHICS_LIGHTS lights of 8 floats: a position or a
// direction (x y z, then 1 for a lamp, 0 for a sun) and a color times its
// intensity (r g b, then a lamp's range, 0 for none). Each block takes 512
// bytes, so that its offset meets every GPU's alignment of uniforms.
#define GRAPHICS_LIGHTS 8
#define GRAPHICS_VIEW_FLOATS 128
// What the shaders read of a block.
#define GRAPHICS_VIEW_BYTES ((8 + 8 * GRAPHICS_LIGHTS) * sizeof(float))

// The atlas: one RGBA texture holding every image drawn.
#define GRAPHICS_ATLAS 2048

typedef struct GraphicsSegment {
    uint32_t first;       // first vertex
    uint32_t count;       // vertices
    int32_t depth;        // drawn with depth (a 3D scene)
    int32_t clear_depth;  // starts a 3D scene: its depth starts empty
    int32_t view;         // its block of uniforms
} GraphicsSegment;

typedef struct GraphicsFrame {
    float clear[4];
    float *vertices;
    size_t vertex_count;
    size_t vertex_capacity;
    GraphicsSegment *segments;
    size_t segment_count;
    size_t segment_capacity;
    float *views;  // GRAPHICS_VIEW_FLOATS per scene, the first for 2D
    size_t view_count;
    size_t view_capacity;
    int32_t *picks;       // when picking: each vertex's solid (see `pick`)
    size_t pick_capacity;
    int32_t picking;      // record `picks` (a frame made for a click)
    int32_t pick;         // the solid being encoded: its number, -1 for one
                          // without clicks, -2 outside solids
    const char *problem;  // a malformed draw list, or NULL
    int32_t quit;         // the app asked to stop
    int32_t titled;       // the app gave a new title
    char title[256];
} GraphicsFrame;

typedef struct GraphicsCamera {
    double view_projection[16];  // by columns
} GraphicsCamera;

// An image packed into the atlas, known by its bytes (the same object, of
// the same length, with the same sampled bytes). A model's textures are
// Strings of their own, made when the model is read.
typedef struct GraphicsImage {
    const String *bytes;
    int64_t length;
    uint64_t sample;
    int32_t x, y, width, height;  // in the atlas; width 0 when it cannot be read
} GraphicsImage;

static struct {
    unsigned char *pixels;  // GRAPHICS_ATLAS squared, RGBA
    GraphicsImage *images;
    size_t count;
    size_t capacity;
    int32_t shelf_x, shelf_y, shelf_height;  // where the next image goes
    int32_t dirty_top, dirty_bottom;          // rows changed since the GPU's copy
    int32_t generation;                       // bumped when the atlas starts over
} graphics_atlas = {.dirty_top = GRAPHICS_ATLAS, .dirty_bottom = 0};

// The images of the frame being encoded (a `List<Bytes>`), or NULL.
static List *graphics_images_list = NULL;
// Set while a frame is encoded for a click: images are not decoded.
static int graphics_no_images = 0;

static void graphics_frame_reset(GraphicsFrame *frame) {
    frame->clear[0] = frame->clear[1] = frame->clear[2] = 0.0f;
    frame->clear[3] = 1.0f;
    frame->vertex_count = 0;
    frame->segment_count = 0;
    frame->view_count = 0;
    frame->problem = NULL;
    frame->pick = -2;
    frame->quit = 0;
    frame->titled = 0;
}

// A new block of uniforms, cleared; gives its index.
static int32_t graphics_view(GraphicsFrame *frame) {
    if (frame->view_count == frame->view_capacity) {
        frame->view_capacity = frame->view_capacity == 0 ? 4 : frame->view_capacity * 2;
        frame->views = realloc(frame->views,
                               frame->view_capacity * GRAPHICS_VIEW_FLOATS * sizeof(float));
    }
    memset(frame->views + frame->view_count * GRAPHICS_VIEW_FLOATS, 0,
           GRAPHICS_VIEW_FLOATS * sizeof(float));
    return (int32_t)frame->view_count++;
}

static void graphics_segment(GraphicsFrame *frame, int depth, int clear_depth, int32_t view) {
    if (!clear_depth && frame->segment_count > 0) {
        GraphicsSegment *last = &frame->segments[frame->segment_count - 1];
        if (last->depth == depth && last->view == view) {
            return;
        }
    }
    if (frame->segment_count == frame->segment_capacity) {
        frame->segment_capacity = frame->segment_capacity == 0 ? 8 : frame->segment_capacity * 2;
        frame->segments = realloc(frame->segments, frame->segment_capacity * sizeof *frame->segments);
    }
    frame->segments[frame->segment_count++] = (GraphicsSegment){
        .first = (uint32_t)frame->vertex_count,
        .count = 0,
        .depth = depth,
        .clear_depth = clear_depth,
        .view = view,
    };
}

// A vertex, all of it: see GRAPHICS_VERTEX_FLOATS.
typedef struct GraphicsVertex {
    double clip[4];
    double color[4];
    double u, v, textured, emissive;
    double normal[3];
    double specular;
    double world[3];
    double shininess;
} GraphicsVertex;

static void graphics_vertex(GraphicsFrame *frame, const GraphicsVertex *vertex) {
    if (frame->vertex_count == frame->vertex_capacity) {
        frame->vertex_capacity = frame->vertex_capacity == 0 ? 1024 : frame->vertex_capacity * 2;
        frame->vertices = realloc(frame->vertices,
                                  frame->vertex_capacity * GRAPHICS_VERTEX_FLOATS * sizeof(float));
    }
    float *out = frame->vertices + frame->vertex_count * GRAPHICS_VERTEX_FLOATS;
    for (int index = 0; index < 4; index++) {
        out[index] = (float)vertex->clip[index];
        out[4 + index] = (float)vertex->color[index];
    }
    out[8] = (float)vertex->u;
    out[9] = (float)vertex->v;
    out[10] = (float)vertex->textured;
    out[11] = (float)vertex->emissive;
    out[12] = (float)vertex->normal[0];
    out[13] = (float)vertex->normal[1];
    out[14] = (float)vertex->normal[2];
    out[15] = (float)vertex->specular;
    out[16] = (float)vertex->world[0];
    out[17] = (float)vertex->world[1];
    out[18] = (float)vertex->world[2];
    out[19] = (float)vertex->shininess;
    if (frame->picking) {
        if (frame->vertex_count >= frame->pick_capacity) {
            frame->pick_capacity = frame->vertex_capacity;
            frame->picks = realloc(frame->picks, frame->pick_capacity * sizeof *frame->picks);
        }
        frame->picks[frame->vertex_count] = frame->pick;
    }
    frame->vertex_count++;
    frame->segments[frame->segment_count - 1].count++;
}

// ----- Images and the atlas ----------------------------------------------------------

// A few bytes from all over `bytes`, to tell images apart cheaply.
static uint64_t graphics_sample(const String *bytes) {
    uint64_t hash = 1469598103934665603ull;
    int64_t length = bytes->length;
    int64_t step = length / 64 + 1;
    for (int64_t at = 0; at < length; at += step) {
        hash = (hash ^ (unsigned char)bytes->bytes[at]) * 1099511628211ull;
    }
    return hash ^ (uint64_t)length;
}

static void graphics_atlas_clear(void) {
    for (size_t index = 0; index < graphics_atlas.count; index++) {
        destrier_release((void *)graphics_atlas.images[index].bytes);
    }
    graphics_atlas.count = 0;
    graphics_atlas.shelf_x = graphics_atlas.shelf_y = graphics_atlas.shelf_height = 0;
    graphics_atlas.generation++;
}

// Room for an image of `width` by `height` (and a pixel around it, so that
// smoothing never reads a neighbour), on shelves from the top.
static bool graphics_atlas_place(int32_t width, int32_t height, int32_t *x, int32_t *y) {
    int32_t padded_width = width + 2, padded_height = height + 2;
    if (padded_width > GRAPHICS_ATLAS || padded_height > GRAPHICS_ATLAS) {
        return false;
    }
    if (graphics_atlas.shelf_x + padded_width > GRAPHICS_ATLAS) {
        graphics_atlas.shelf_y += graphics_atlas.shelf_height;
        graphics_atlas.shelf_x = 0;
        graphics_atlas.shelf_height = 0;
    }
    if (graphics_atlas.shelf_y + padded_height > GRAPHICS_ATLAS) {
        return false;
    }
    *x = graphics_atlas.shelf_x + 1;
    *y = graphics_atlas.shelf_y + 1;
    graphics_atlas.shelf_x += padded_width;
    if (padded_height > graphics_atlas.shelf_height) {
        graphics_atlas.shelf_height = padded_height;
    }
    return true;
}

// Copies decoded pixels into the atlas at (x, y), repeating the edges into
// the pixel around them.
static void graphics_atlas_copy(const unsigned char *pixels, int32_t width, int32_t height,
                                int32_t x, int32_t y) {
    unsigned char *atlas = graphics_atlas.pixels;
    for (int32_t row = -1; row <= height; row++) {
        int32_t from_row = row < 0 ? 0 : row >= height ? height - 1 : row;
        for (int32_t column = -1; column <= width; column++) {
            int32_t from_column = column < 0 ? 0 : column >= width ? width - 1 : column;
            const unsigned char *from = pixels + ((size_t)from_row * width + from_column) * 4;
            unsigned char *to = atlas + ((size_t)(y + row) * GRAPHICS_ATLAS + (x + column)) * 4;
            memcpy(to, from, 4);
        }
    }
    if (y - 1 < graphics_atlas.dirty_top) {
        graphics_atlas.dirty_top = y - 1;
    }
    if (y + height + 1 > graphics_atlas.dirty_bottom) {
        graphics_atlas.dirty_bottom = y + height + 1;
    }
}

// The image `bytes` in the atlas, decoded and packed the first time.
static const GraphicsImage *graphics_atlas_image(const String *bytes) {
    uint64_t sample = graphics_sample(bytes);
    for (size_t index = 0; index < graphics_atlas.count; index++) {
        GraphicsImage *image = &graphics_atlas.images[index];
        if (image->length == bytes->length && image->sample == sample &&
            (image->bytes == bytes ||
             memcmp(image->bytes->bytes, bytes->bytes, (size_t)bytes->length) == 0)) {
            return image;
        }
    }
    if (graphics_atlas.pixels == NULL) {
        graphics_atlas.pixels = calloc((size_t)GRAPHICS_ATLAS * GRAPHICS_ATLAS, 4);
    }
    int width = 0, height = 0, channels = 0;
    unsigned char *pixels = NULL;
    if (bytes->length > 0 && bytes->length < INT32_MAX) {
        pixels = stbi_load_from_memory((const unsigned char *)bytes->bytes, (int)bytes->length,
                                       &width, &height, &channels, 4);
    }
    int32_t x = 0, y = 0;
    bool placed = pixels != NULL && graphics_atlas_place(width, height, &x, &y);
    if (pixels != NULL && !placed) {
        // Full: start over (the images of this frame are placed again as
        // they come), unless the image is bigger than the atlas.
        graphics_atlas_clear();
        placed = graphics_atlas_place(width, height, &x, &y);
    }
    if (placed) {
        graphics_atlas_copy(pixels, width, height, x, y);
    } else if (pixels != NULL) {
        fprintf(stderr, "graphics: an image of %d by %d pixels is bigger than the atlas (%d)\n",
                width, height, GRAPHICS_ATLAS);
    } else {
        fprintf(stderr, "graphics: an image is not a PNG or JPEG file it can read\n");
    }
    stbi_image_free(pixels);
    if (graphics_atlas.count == graphics_atlas.capacity) {
        graphics_atlas.capacity = graphics_atlas.capacity == 0 ? 16 : graphics_atlas.capacity * 2;
        graphics_atlas.images = realloc(graphics_atlas.images,
                                        graphics_atlas.capacity * sizeof *graphics_atlas.images);
    }
    destrier_retain((void *)bytes);
    GraphicsImage *image = &graphics_atlas.images[graphics_atlas.count++];
    *image = (GraphicsImage){
        .bytes = bytes,
        .length = bytes->length,
        .sample = sample,
        .x = x,
        .y = y,
        .width = placed ? width : 0,
        .height = placed ? height : 0,
    };
    return image;
}

// The frame's image at `index` (a number of the draw list), or NULL.
static const GraphicsImage *graphics_frame_image(double index) {
    if (graphics_no_images || graphics_images_list == NULL || index < 0 ||
        index >= (double)graphics_images_list->length) {
        return NULL;
    }
    String **items = (String **)graphics_images_list->data;
    const GraphicsImage *image = graphics_atlas_image(items[(int64_t)index]);
    return image->width > 0 ? image : NULL;
}

// ----- 2D --------------------------------------------------------------------------

// A point of a 2D item, through its transform, into clip space; with `u` and
// `v` in the atlas when `textured`.
static void graphics_point_2d(GraphicsFrame *frame, const double *transform, double x, double y,
                              const double color[4], double width, double height, double u,
                              double v, double textured) {
    double px = transform[0] * x + transform[2] * y + transform[4];
    double py = transform[1] * x + transform[3] * y + transform[5];
    GraphicsVertex vertex = {
        .clip = {px / width * 2.0 - 1.0, 1.0 - py / height * 2.0, 0.0, 1.0},
        .color = {color[0], color[1], color[2], color[3]},
        .u = u,
        .v = v,
        .textured = textured,
        .emissive = 1.0,
    };
    graphics_vertex(frame, &vertex);
}

static void graphics_triangle_2d(GraphicsFrame *frame, const double *transform, const double *a,
                                 const double *b, const double *c, const double color[4],
                                 double width, double height) {
    graphics_point_2d(frame, transform, a[0], a[1], color, width, height, 0, 0, 0);
    graphics_point_2d(frame, transform, b[0], b[1], color, width, height, 0, 0, 0);
    graphics_point_2d(frame, transform, c[0], c[1], color, width, height, 0, 0, 0);
}

// Twice the signed area of the triangle a b c (its sign tells which way it
// turns).
static double graphics_turn(const double *a, const double *b, const double *c) {
    return (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
}

static bool graphics_inside_triangle(const double *point, const double *a, const double *b,
                                     const double *c, double sign) {
    return sign * graphics_turn(a, b, point) >= 0 && sign * graphics_turn(b, c, point) >= 0 &&
           sign * graphics_turn(c, a, point) >= 0;
}

// A simple polygon (convex or not) through `points`, cut into triangles by
// clipping ears; a polygon whose sides cross is filled as far as that goes.
static void graphics_polygon_fill(GraphicsFrame *frame, const double *transform,
                                  const double *points, int64_t count, const double color[4],
                                  double width, double height) {
    if (count < 3 || color[3] <= 0.0) {
        return;
    }
    double area = 0.0;
    for (int64_t index = 0; index < count; index++) {
        int64_t next = (index + 1) % count;
        area += points[2 * index] * points[2 * next + 1] - points[2 * next] * points[2 * index + 1];
    }
    double sign = area >= 0.0 ? 1.0 : -1.0;
    int64_t *left = malloc((size_t)count * sizeof *left);
    for (int64_t index = 0; index < count; index++) {
        left[index] = index;
    }
    int64_t remaining = count;
    int64_t at = 0;
    int64_t tries = 0;
    while (remaining > 3 && tries < remaining) {
        int64_t previous = left[(at + remaining - 1) % remaining];
        int64_t current = left[at % remaining];
        int64_t next = left[(at + 1) % remaining];
        const double *a = points + 2 * previous, *b = points + 2 * current, *c = points + 2 * next;
        bool ear = sign * graphics_turn(a, b, c) > 0;
        for (int64_t other = 0; ear && other < remaining; other++) {
            int64_t point = left[other];
            if (point == previous || point == current || point == next) {
                continue;
            }
            if (graphics_inside_triangle(points + 2 * point, a, b, c, sign)) {
                ear = false;
            }
        }
        if (ear) {
            graphics_triangle_2d(frame, transform, a, b, c, color, width, height);
            int64_t removed = at % remaining;
            memmove(left + removed, left + removed + 1,
                    (size_t)(remaining - removed - 1) * sizeof *left);
            remaining--;
            tries = 0;
            at = removed;
        } else {
            at++;
            tries++;
        }
    }
    // What is left: an ear (or, for crossing sides, a fan of the rest).
    for (int64_t index = 1; index + 1 < remaining; index++) {
        graphics_triangle_2d(frame, transform, points + 2 * left[0], points + 2 * left[index],
                             points + 2 * left[index + 1], color, width, height);
    }
    free(left);
}

// A disc of `radius` at (x, y), for the joins of lines.
static void graphics_dot(GraphicsFrame *frame, const double *transform, double x, double y,
                         double radius, const double color[4], double width, double height) {
    enum { SIDES = 12 };
    double center[2] = {x, y};
    for (int side = 0; side < SIDES; side++) {
        double first = 2.0 * 3.14159265358979323846 * side / SIDES;
        double second = 2.0 * 3.14159265358979323846 * (side + 1) / SIDES;
        double a[2] = {x + radius * cos(first), y + radius * sin(first)};
        double b[2] = {x + radius * cos(second), y + radius * sin(second)};
        graphics_triangle_2d(frame, transform, center, a, b, color, width, height);
    }
}

// A line `thickness` wide through `points`, back to the first when `closed`,
// with round joins and ends.
static void graphics_polyline(GraphicsFrame *frame, const double *transform, const double *points,
                              int64_t count, bool closed, double thickness, const double color[4],
                              double width, double height) {
    if (count < 2 || thickness <= 0.0 || color[3] <= 0.0) {
        return;
    }
    double half = thickness / 2.0;
    int64_t sides = closed ? count : count - 1;
    for (int64_t index = 0; index < sides; index++) {
        const double *a = points + 2 * index;
        const double *b = points + 2 * ((index + 1) % count);
        double dx = b[0] - a[0], dy = b[1] - a[1];
        double length = sqrt(dx * dx + dy * dy);
        if (length == 0.0) {
            continue;
        }
        double nx = -dy / length * half, ny = dx / length * half;
        double corners[4][2] = {
            {a[0] + nx, a[1] + ny},
            {b[0] + nx, b[1] + ny},
            {b[0] - nx, b[1] - ny},
            {a[0] - nx, a[1] - ny},
        };
        graphics_triangle_2d(frame, transform, corners[0], corners[1], corners[2], color, width,
                             height);
        graphics_triangle_2d(frame, transform, corners[0], corners[2], corners[3], color, width,
                             height);
    }
    // Joins: a disc at every corner (none at the ends of an open line
    // narrower than 2 pixels, where it would show as a blob).
    for (int64_t index = 0; index < count; index++) {
        bool end = !closed && (index == 0 || index == count - 1);
        if (end && thickness < 2.0) {
            continue;
        }
        graphics_dot(frame, transform, points[2 * index], points[2 * index + 1], half, color,
                     width, height);
    }
}

// The outline of a rectangle with rounded corners, as points.
static double *graphics_rounded(const double *box, double radius, int64_t *count) {
    double x = box[0], y = box[1], w = box[2], h = box[3];
    double most = (w < h ? w : h) / 2.0;
    if (radius > most) {
        radius = most;
    }
    if (radius <= 0.0) {
        double *points = malloc(8 * sizeof *points);
        double corners[8] = {x, y, x + w, y, x + w, y + h, x, y + h};
        memcpy(points, corners, sizeof corners);
        *count = 4;
        return points;
    }
    enum { STEPS = 8 };
    double *points = malloc(4 * (STEPS + 1) * 2 * sizeof *points);
    const double centers[4][2] = {
        {x + w - radius, y + radius},
        {x + w - radius, y + h - radius},
        {x + radius, y + h - radius},
        {x + radius, y + radius},
    };
    int64_t at = 0;
    for (int corner = 0; corner < 4; corner++) {
        double start = -3.14159265358979323846 / 2.0 + corner * 3.14159265358979323846 / 2.0;
        for (int step = 0; step <= STEPS; step++) {
            double angle = start + (3.14159265358979323846 / 2.0) * step / STEPS;
            points[at++] = centers[corner][0] + radius * cos(angle);
            points[at++] = centers[corner][1] + radius * sin(angle);
        }
    }
    *count = at / 2;
    return points;
}

// An image (or the `part` of it: x y width height in its pixels, width
// below 0 for all of it) in the rectangle x y width height (a width below 0
// for the part's own size), tinted by `tint`.
static void graphics_sprite(GraphicsFrame *frame, const double *transform, const double tint[4],
                            const GraphicsImage *image, const double *place, const double *part,
                            double width, double height) {
    double px = 0, py = 0, pw = image->width, ph = image->height;
    if (part[2] >= 0.0) {
        px = part[0], py = part[1], pw = part[2], ph = part[3];
    }
    double x = place[0], y = place[1];
    double w = place[2] >= 0.0 ? place[2] : pw;
    double h = place[3] >= 0.0 ? place[3] : ph;
    double u0 = (image->x + px) / GRAPHICS_ATLAS, v0 = (image->y + py) / GRAPHICS_ATLAS;
    double u1 = (image->x + px + pw) / GRAPHICS_ATLAS, v1 = (image->y + py + ph) / GRAPHICS_ATLAS;
    const double corners[4][4] = {
        {x, y, u0, v0},
        {x + w, y, u1, v0},
        {x + w, y + h, u1, v1},
        {x, y + h, u0, v1},
    };
    static const int order[6] = {0, 1, 2, 0, 2, 3};
    for (int index = 0; index < 6; index++) {
        const double *corner = corners[order[index]];
        graphics_point_2d(frame, transform, corner[0], corner[1], tint, width, height, corner[2],
                          corner[3], 1.0);
    }
}

// ----- 3D --------------------------------------------------------------------------

static void graphics_multiply(const double a[16], const double b[16], double out[16]) {
    double result[16];
    for (int column = 0; column < 4; column++) {
        for (int row = 0; row < 4; row++) {
            double sum = 0.0;
            for (int k = 0; k < 4; k++) {
                sum += a[k * 4 + row] * b[column * 4 + k];
            }
            result[column * 4 + row] = sum;
        }
    }
    memcpy(out, result, sizeof result);
}

static void graphics_normalize(double vector[3]) {
    double length = sqrt(vector[0] * vector[0] + vector[1] * vector[1] + vector[2] * vector[2]);
    if (length > 0.0) {
        vector[0] /= length;
        vector[1] /= length;
        vector[2] /= length;
    }
}

static void graphics_cross(const double a[3], const double b[3], double out[3]) {
    out[0] = a[1] * b[2] - a[2] * b[1];
    out[1] = a[2] * b[0] - a[0] * b[2];
    out[2] = a[0] * b[1] - a[1] * b[0];
}

// A camera at `eye` looking at `target`: a right-handed view with y up, and a
// perspective projection to WebGPU's clip space (z from 0 to 1).
static void graphics_camera(GraphicsCamera *camera, const double *values, double aspect) {
    const double *eye = values, *target = values + 3, *up = values + 6;
    double fov = values[9] * 3.14159265358979323846 / 180.0;
    double near = values[10], far = values[11];
    double forward[3] = {target[0] - eye[0], target[1] - eye[1], target[2] - eye[2]};
    graphics_normalize(forward);
    double side[3];
    graphics_cross(forward, up, side);
    graphics_normalize(side);
    double upward[3];
    graphics_cross(side, forward, upward);
    double view[16] = {
        side[0], upward[0], -forward[0], 0.0,
        side[1], upward[1], -forward[1], 0.0,
        side[2], upward[2], -forward[2], 0.0,
        -(side[0] * eye[0] + side[1] * eye[1] + side[2] * eye[2]),
        -(upward[0] * eye[0] + upward[1] * eye[1] + upward[2] * eye[2]),
        forward[0] * eye[0] + forward[1] * eye[1] + forward[2] * eye[2],
        1.0,
    };
    double focal = 1.0 / tan(fov / 2.0);
    double projection[16] = {
        focal / aspect, 0.0, 0.0, 0.0,
        0.0, focal, 0.0, 0.0,
        0.0, 0.0, far / (near - far), -1.0,
        0.0, 0.0, near * far / (near - far), 0.0,
    };
    graphics_multiply(projection, view, camera->view_projection);
}

// A solid's material as the draw list gives it, with its image placed.
typedef struct GraphicsMaterial {
    double color[4];
    double specular, shininess, emissive;
    const GraphicsImage *image;  // NULL for none
} GraphicsMaterial;

static GraphicsMaterial graphics_material(GraphicsFrame *frame, const double *values) {
    frame->pick = (int32_t)values[8];
    GraphicsMaterial material = {
        .color = {values[0], values[1], values[2], values[3]},
        .specular = values[4],
        .shininess = values[5] > 1.0 ? values[5] : 1.0,
        .emissive = values[6] != 0.0 ? 1.0 : 0.0,
        .image = graphics_frame_image(values[7]),
    };
    return material;
}

// A corner of a solid: its place and normal in the solid's own space, and
// its place on the image (0 to 1).
typedef struct GraphicsCorner {
    double position[3];
    double normal[3];
    double u, v;
} GraphicsCorner;

// A triangle of a 3D item, through its model matrix and the camera.
static void graphics_triangle_3d(GraphicsFrame *frame, const GraphicsCamera *camera,
                                 const double model[16], const GraphicsCorner corners[3],
                                 const GraphicsMaterial *material) {
    for (int corner = 0; corner < 3; corner++) {
        const GraphicsCorner *from = &corners[corner];
        GraphicsVertex vertex = {
            .color = {material->color[0], material->color[1], material->color[2],
                      material->color[3]},
            .emissive = material->emissive,
            .specular = material->specular,
            .shininess = material->shininess,
        };
        double world[4];
        for (int row = 0; row < 4; row++) {
            world[row] = model[row] * from->position[0] + model[4 + row] * from->position[1] +
                         model[8 + row] * from->position[2] + model[12 + row];
        }
        for (int row = 0; row < 3; row++) {
            vertex.world[row] = world[row];
            vertex.normal[row] = model[row] * from->normal[0] + model[4 + row] * from->normal[1] +
                                 model[8 + row] * from->normal[2];
        }
        graphics_normalize(vertex.normal);
        const double *matrix = camera->view_projection;
        for (int row = 0; row < 4; row++) {
            vertex.clip[row] = matrix[row] * world[0] + matrix[4 + row] * world[1] +
                               matrix[8 + row] * world[2] + matrix[12 + row] * world[3];
        }
        if (material->image != NULL) {
            const GraphicsImage *image = material->image;
            vertex.u = (image->x + from->u * image->width) / GRAPHICS_ATLAS;
            vertex.v = (image->y + from->v * image->height) / GRAPHICS_ATLAS;
            vertex.textured = 1.0;
        }
        graphics_vertex(frame, &vertex);
    }
}

// A flat rectangle of a solid: its `center`, and half of it `across` (to
// the right) and `up`, as seen from outside (across x up points out); its
// image's top left is at -across +up.
static void graphics_face(GraphicsFrame *frame, const GraphicsCamera *camera,
                          const double model[16], const double center[3], const double across[3],
                          const double up[3], const GraphicsMaterial *material) {
    double normal[3];
    graphics_cross(across, up, normal);
    graphics_normalize(normal);
    static const double signs[4][2] = {{-1, -1}, {1, -1}, {1, 1}, {-1, 1}};
    GraphicsCorner corners[4];
    for (int corner = 0; corner < 4; corner++) {
        for (int axis = 0; axis < 3; axis++) {
            corners[corner].position[axis] = center[axis] + signs[corner][0] * across[axis] +
                                             signs[corner][1] * up[axis];
            corners[corner].normal[axis] = normal[axis];
        }
        corners[corner].u = (signs[corner][0] + 1.0) / 2.0;
        corners[corner].v = (1.0 - signs[corner][1]) / 2.0;
    }
    // Counterclockwise seen from outside (from the side the normal points to).
    GraphicsCorner one[3] = {corners[0], corners[1], corners[2]};
    GraphicsCorner two[3] = {corners[0], corners[2], corners[3]};
    graphics_triangle_3d(frame, camera, model, one, material);
    graphics_triangle_3d(frame, camera, model, two, material);
}

static void graphics_box(GraphicsFrame *frame, const GraphicsCamera *camera, const double model[16],
                         const GraphicsMaterial *material, double width, double height,
                         double depth) {
    double x = width / 2.0, y = height / 2.0, z = depth / 2.0;
    // Each face: its center, then across and up as seen from outside.
    const double faces[6][9] = {
        {0, 0, z, x, 0, 0, 0, y, 0},    // front (+z)
        {0, 0, -z, -x, 0, 0, 0, y, 0},  // back
        {x, 0, 0, 0, 0, -z, 0, y, 0},   // right (+x)
        {-x, 0, 0, 0, 0, z, 0, y, 0},   // left
        {0, y, 0, x, 0, 0, 0, 0, -z},   // top (+y)
        {0, -y, 0, x, 0, 0, 0, 0, z},   // bottom
    };
    for (int face = 0; face < 6; face++) {
        graphics_face(frame, camera, model, faces[face], faces[face] + 3, faces[face] + 6,
                      material);
    }
}

// A plane `width` by `depth` in x and z, facing up (+y).
static void graphics_plane(GraphicsFrame *frame, const GraphicsCamera *camera,
                           const double model[16], const GraphicsMaterial *material, double width,
                           double depth) {
    const double center[3] = {0, 0, 0};
    const double across[3] = {width / 2.0, 0, 0};
    const double up[3] = {0, 0, -depth / 2.0};
    graphics_face(frame, camera, model, center, across, up, material);
}

// A sphere, smooth: each corner's normal points from the center.
static void graphics_sphere(GraphicsFrame *frame, const GraphicsCamera *camera,
                            const double model[16], const GraphicsMaterial *material,
                            double radius) {
    enum { RINGS = 24, SLICES = 48 };
    const double pi = 3.14159265358979323846;
    for (int ring = 0; ring < RINGS; ring++) {
        for (int slice = 0; slice < SLICES; slice++) {
            const int steps[4][2] = {
                {ring, slice}, {ring + 1, slice}, {ring + 1, slice + 1}, {ring, slice + 1}};
            GraphicsCorner corners[4];
            for (int corner = 0; corner < 4; corner++) {
                double down = pi * steps[corner][0] / RINGS;
                double around = 2 * pi * steps[corner][1] / SLICES;
                double unit[3] = {sin(down) * sin(around), cos(down), sin(down) * cos(around)};
                for (int axis = 0; axis < 3; axis++) {
                    corners[corner].position[axis] = radius * unit[axis];
                    corners[corner].normal[axis] = unit[axis];
                }
                corners[corner].u = (double)steps[corner][1] / SLICES;
                corners[corner].v = (double)steps[corner][0] / RINGS;
            }
            GraphicsCorner one[3] = {corners[0], corners[1], corners[2]};
            GraphicsCorner two[3] = {corners[0], corners[2], corners[3]};
            // At the poles, one of the two triangles has two corners in the
            // same place: it is left out.
            if (ring < RINGS - 1) {
                graphics_triangle_3d(frame, camera, model, one, material);
            }
            if (ring > 0) {
                graphics_triangle_3d(frame, camera, model, two, material);
            }
        }
    }
}

// A mesh: `count` points and `triangles` triangles of indices into them,
// counterclockwise seen from outside, each lit flat (one normal each).
static void graphics_mesh(GraphicsFrame *frame, const GraphicsCamera *camera,
                          const double model[16], const GraphicsMaterial *material,
                          const double *points, int64_t count, const double *indices,
                          int64_t triangles) {
    for (int64_t triangle = 0; triangle < triangles; triangle++) {
        GraphicsCorner corners[3];
        bool valid = true;
        for (int corner = 0; corner < 3; corner++) {
            double index = indices[3 * triangle + corner];
            if (index < 0 || index >= (double)count) {
                valid = false;
                break;
            }
            const double *point = points + 3 * (int64_t)index;
            memcpy(corners[corner].position, point, 3 * sizeof(double));
            corners[corner].u = corner == 1 ? 1.0 : 0.0;
            corners[corner].v = corner == 2 ? 1.0 : 0.0;
        }
        if (!valid) {
            continue;
        }
        double first[3], second[3], normal[3];
        for (int axis = 0; axis < 3; axis++) {
            first[axis] = corners[1].position[axis] - corners[0].position[axis];
            second[axis] = corners[2].position[axis] - corners[0].position[axis];
        }
        graphics_cross(first, second, normal);
        graphics_normalize(normal);
        for (int corner = 0; corner < 3; corner++) {
            memcpy(corners[corner].normal, normal, sizeof normal);
        }
        graphics_triangle_3d(frame, camera, model, corners, material);
    }
}

// ----- Models (glTF) ---------------------------------------------------------------

// A part of a model: triangles with one material, in the model's own space
// (its nodes' transforms applied), 8 floats a corner: position, normal, u v.
typedef struct GraphicsModelPart {
    float *corners;
    size_t count;  // corners, three a triangle
    double color[4];
    double specular, shininess, emissive;
    String *texture;  // the base color image's bytes, or NULL
} GraphicsModelPart;

// A model read from a glTF file (binary .glb, or .gltf with its buffers in
// data: URIs), known by its bytes like an image; read once, kept.
typedef struct GraphicsModel {
    const String *bytes;
    int64_t length;
    uint64_t sample;
    GraphicsModelPart *parts;
    size_t part_count;
} GraphicsModel;

static struct {
    GraphicsModel *models;
    size_t count;
    size_t capacity;
} graphics_models;

// The bytes of a glTF image: its buffer view, or a base64 data: URI. NULL
// when it is elsewhere (a file beside the model: not supported).
static String *graphics_model_image(const cgltf_image *image) {
    if (image == NULL) {
        return NULL;
    }
    if (image->buffer_view != NULL && image->buffer_view->buffer->data != NULL) {
        const cgltf_buffer_view *view = image->buffer_view;
        return destrier_string_new((const char *)view->buffer->data + view->offset,
                                   (int64_t)view->size);
    }
    if (image->uri != NULL && strncmp(image->uri, "data:", 5) == 0) {
        const char *comma = strstr(image->uri, ";base64,");
        if (comma == NULL) {
            return NULL;
        }
        const char *text = comma + 8;
        size_t length = strlen(text);
        size_t size = length / 4 * 3;
        if (length >= 1 && text[length - 1] == '=') size--;
        if (length >= 2 && text[length - 2] == '=') size--;
        cgltf_options options = {0};
        void *data = NULL;
        if (cgltf_load_buffer_base64(&options, size, text, &data) != cgltf_result_success) {
            return NULL;
        }
        String *bytes = destrier_string_new((const char *)data, (int64_t)size);
        free(data);
        return bytes;
    }
    return NULL;
}

// A node's triangles, through its matrix in the model, added to `model`'s
// parts; then its children's.
static void graphics_model_node(GraphicsModel *model, const cgltf_node *node) {
    if (node->mesh != NULL) {
        cgltf_float matrix[16];
        cgltf_node_transform_world(node, matrix);
        // Normals go through the cofactors of the matrix (its inverse,
        // transposed, times its determinant); a mirroring matrix turns the
        // triangles over, so their corners are taken the other way round.
        const float *m = matrix;
        double cofactor[9];
        for (int row = 0; row < 3; row++) {
            for (int column = 0; column < 3; column++) {
                // m by columns: row r, column c is m[4 c + r].
#define GRAPHICS_AT(r, c) ((double)m[4 * ((c) % 3) + (r) % 3])
                cofactor[3 * row + column] =
                    GRAPHICS_AT(row + 1, column + 1) * GRAPHICS_AT(row + 2, column + 2) -
                    GRAPHICS_AT(row + 1, column + 2) * GRAPHICS_AT(row + 2, column + 1);
            }
        }
        double determinant = GRAPHICS_AT(0, 0) * cofactor[0] + GRAPHICS_AT(0, 1) * cofactor[1] +
                             GRAPHICS_AT(0, 2) * cofactor[2];
#undef GRAPHICS_AT
        bool mirrored = determinant < 0;
        for (cgltf_size index = 0; index < node->mesh->primitives_count; index++) {
            const cgltf_primitive *primitive = &node->mesh->primitives[index];
            if (primitive->type != cgltf_primitive_type_triangles) {
                continue;
            }
            const cgltf_accessor *positions = NULL, *normals = NULL, *surfaces = NULL;
            for (cgltf_size at = 0; at < primitive->attributes_count; at++) {
                const cgltf_attribute *attribute = &primitive->attributes[at];
                if (attribute->type == cgltf_attribute_type_position) {
                    positions = attribute->data;
                } else if (attribute->type == cgltf_attribute_type_normal) {
                    normals = attribute->data;
                } else if (attribute->type == cgltf_attribute_type_texcoord &&
                           attribute->index == 0) {
                    surfaces = attribute->data;
                }
            }
            if (positions == NULL) {
                continue;
            }
            cgltf_size count = primitive->indices != NULL ? primitive->indices->count
                                                          : positions->count;
            count -= count % 3;
            GraphicsModelPart part = {
                .corners = malloc((count > 0 ? count : 1) * 8 * sizeof(float)),
                .count = 0,
                .color = {1, 1, 1, 1},
                .specular = 0.2,
                .shininess = 32.0,
            };
            const cgltf_material *material = primitive->material;
            if (material != NULL) {
                const cgltf_pbr_metallic_roughness *pbr = &material->pbr_metallic_roughness;
                if (material->has_pbr_metallic_roughness) {
                    for (int at = 0; at < 4; at++) {
                        part.color[at] = pbr->base_color_factor[at];
                    }
                    // Smoother surfaces shine more, in smaller highlights.
                    double smooth = 1.0 - pbr->roughness_factor;
                    part.specular = 0.04 + 0.6 * smooth * smooth;
                    part.shininess = 2.0 + 126.0 * smooth * smooth;
                    if (pbr->base_color_texture.texture != NULL) {
                        part.texture = graphics_model_image(pbr->base_color_texture.texture->image);
                    }
                }
                if (material->unlit) {
                    part.emissive = 1.0;
                }
            }
            for (cgltf_size corner = 0; corner < count; corner++) {
                // Mirrored: corners 1 and 2 of each triangle swap places.
                cgltf_size within = corner % 3;
                cgltf_size taken = mirrored && within > 0 ? corner - within + (3 - within) : corner;
                cgltf_size vertex = primitive->indices != NULL
                                        ? cgltf_accessor_read_index(primitive->indices, taken)
                                        : taken;
                float *out = part.corners + part.count * 8;
                cgltf_float position[3] = {0, 0, 0}, normal[3] = {0, 0, 0}, uv[2] = {0, 0};
                cgltf_accessor_read_float(positions, vertex, position, 3);
                for (int row = 0; row < 3; row++) {
                    out[row] = m[row] * position[0] + m[4 + row] * position[1] +
                               m[8 + row] * position[2] + m[12 + row];
                }
                if (normals != NULL) {
                    cgltf_accessor_read_float(normals, vertex, normal, 3);
                    double turned[3];
                    for (int row = 0; row < 3; row++) {
                        turned[row] = cofactor[3 * row] * normal[0] +
                                      cofactor[3 * row + 1] * normal[1] +
                                      cofactor[3 * row + 2] * normal[2];
                    }
                    graphics_normalize(turned);
                    for (int row = 0; row < 3; row++) {
                        out[3 + row] = (float)turned[row];
                    }
                } else {
                    out[3] = out[4] = out[5] = 0.0f;  // filled in below
                }
                if (surfaces != NULL) {
                    cgltf_accessor_read_float(surfaces, vertex, uv, 2);
                }
                // The atlas cannot repeat an image: places outside it are
                // held at its edge.
                out[6] = uv[0] < 0 ? 0.0f : uv[0] > 1 ? 1.0f : uv[0];
                out[7] = uv[1] < 0 ? 0.0f : uv[1] > 1 ? 1.0f : uv[1];
                part.count++;
            }
            if (normals == NULL) {
                // Flat: each triangle's own normal.
                for (size_t first = 0; first + 2 < part.count; first += 3) {
                    float *a = part.corners + first * 8, *b = a + 8, *c = b + 8;
                    double one[3], two[3], normal_of[3];
                    for (int axis = 0; axis < 3; axis++) {
                        one[axis] = b[axis] - a[axis];
                        two[axis] = c[axis] - a[axis];
                    }
                    graphics_cross(one, two, normal_of);
                    graphics_normalize(normal_of);
                    for (int corner = 0; corner < 3; corner++) {
                        for (int axis = 0; axis < 3; axis++) {
                            a[corner * 8 + 3 + axis] = (float)normal_of[axis];
                        }
                    }
                }
            }
            if (material != NULL && material->double_sided && part.count > 0) {
                // Seen from both sides: each triangle again, turned over.
                part.corners = realloc(part.corners, part.count * 2 * 8 * sizeof(float));
                for (size_t first = 0; first + 2 < part.count; first += 3) {
                    for (int corner = 0; corner < 3; corner++) {
                        const float *from = part.corners + (first + (3 - corner) % 3) * 8;
                        float *to = part.corners + (part.count + first + corner) * 8;
                        memcpy(to, from, 8 * sizeof(float));
                        for (int axis = 3; axis < 6; axis++) {
                            to[axis] = -to[axis];
                        }
                    }
                }
                part.count *= 2;
            }
            model->parts = realloc(model->parts, (model->part_count + 1) * sizeof *model->parts);
            model->parts[model->part_count++] = part;
        }
    }
    for (cgltf_size index = 0; index < node->children_count; index++) {
        graphics_model_node(model, node->children[index]);
    }
}

// Reads a glTF file into `model`'s parts; false (with why on standard
// error) when it cannot.
static bool graphics_model_read(GraphicsModel *model, const String *bytes) {
    cgltf_options options = {0};
    cgltf_data *data = NULL;
    const char *problem = NULL;
    if (cgltf_parse(&options, bytes->bytes, (cgltf_size)bytes->length, &data) !=
        cgltf_result_success) {
        problem = "not a glTF file it can read";
    }
    for (cgltf_size index = 0; problem == NULL && index < data->buffers_count; index++) {
        const char *uri = data->buffers[index].uri;
        if (uri != NULL && strncmp(uri, "data:", 5) != 0) {
            problem = "its buffers are in files beside it (use a .glb file)";
        }
    }
    if (problem == NULL && cgltf_load_buffers(&options, data, NULL) != cgltf_result_success) {
        problem = "its buffers cannot be read";
    }
    if (problem == NULL && cgltf_validate(data) != cgltf_result_success) {
        problem = "it is not valid glTF";
    }
    if (problem == NULL) {
        const cgltf_scene *scene =
            data->scene != NULL ? data->scene : data->scenes_count > 0 ? &data->scenes[0] : NULL;
        if (scene != NULL) {
            for (cgltf_size index = 0; index < scene->nodes_count; index++) {
                graphics_model_node(model, scene->nodes[index]);
            }
        } else {
            for (cgltf_size index = 0; index < data->nodes_count; index++) {
                if (data->nodes[index].parent == NULL) {
                    graphics_model_node(model, &data->nodes[index]);
                }
            }
        }
    }
    if (data != NULL) {
        cgltf_free(data);
    }
    if (problem != NULL) {
        fprintf(stderr, "graphics: a model is %s\n", problem);
        return false;
    }
    return true;
}

// The frame's file at `index` (a number of the draw list) as a model, read
// the first time; NULL when it cannot be read.
static const GraphicsModel *graphics_frame_model(double index) {
    if (graphics_images_list == NULL || index < 0 ||
        index >= (double)graphics_images_list->length) {
        return NULL;
    }
    const String *bytes = ((String **)graphics_images_list->data)[(int64_t)index];
    uint64_t sample = graphics_sample(bytes);
    for (size_t at = 0; at < graphics_models.count; at++) {
        GraphicsModel *model = &graphics_models.models[at];
        if (model->length == bytes->length && model->sample == sample &&
            (model->bytes == bytes ||
             memcmp(model->bytes->bytes, bytes->bytes, (size_t)bytes->length) == 0)) {
            return model->parts != NULL ? model : NULL;
        }
    }
    if (graphics_models.count == graphics_models.capacity) {
        graphics_models.capacity = graphics_models.capacity == 0 ? 8 : graphics_models.capacity * 2;
        graphics_models.models = realloc(graphics_models.models,
                                         graphics_models.capacity * sizeof *graphics_models.models);
    }
    destrier_retain((void *)bytes);
    GraphicsModel *model = &graphics_models.models[graphics_models.count++];
    *model = (GraphicsModel){.bytes = bytes, .length = bytes->length, .sample = sample};
    if (!graphics_model_read(model, bytes) || model->part_count == 0) {
        free(model->parts);
        model->parts = NULL;
        return NULL;
    }
    return model;
}

// A model's triangles, through `matrix` and the camera, their colors
// multiplied by `tint`.
static void graphics_model(GraphicsFrame *frame, const GraphicsCamera *camera,
                           const double matrix[16], const double tint[4],
                           const GraphicsModel *model) {
    for (size_t index = 0; index < model->part_count; index++) {
        const GraphicsModelPart *part = &model->parts[index];
        GraphicsMaterial material = {
            .specular = part->specular,
            .shininess = part->shininess,
            .emissive = part->emissive,
        };
        for (int at = 0; at < 4; at++) {
            material.color[at] = part->color[at] * tint[at];
        }
        if (part->texture != NULL && !graphics_no_images) {
            const GraphicsImage *image = graphics_atlas_image(part->texture);
            material.image = image->width > 0 ? image : NULL;
        }
        for (size_t first = 0; first + 2 < part->count; first += 3) {
            GraphicsCorner corners[3];
            for (int corner = 0; corner < 3; corner++) {
                const float *from = part->corners + (first + corner) * 8;
                for (int axis = 0; axis < 3; axis++) {
                    corners[corner].position[axis] = from[axis];
                    corners[corner].normal[axis] = from[3 + axis];
                }
                corners[corner].u = from[6];
                corners[corner].v = from[7];
            }
            graphics_triangle_3d(frame, camera, matrix, corners, &material);
        }
    }
}

// Adds a light to the scene's uniforms: `position` (w 1 for a lamp) and
// `color` (w the range).
static void graphics_light(GraphicsFrame *frame, int32_t view, const double position[4],
                           const double color[4]) {
    float *block = frame->views + (size_t)view * GRAPHICS_VIEW_FLOATS;
    int count = (int)block[7];
    if (count >= GRAPHICS_LIGHTS) {
        return;
    }
    float *light = block + 8 + count * 8;
    for (int index = 0; index < 4; index++) {
        light[index] = (float)position[index];
        light[4 + index] = (float)color[index];
    }
    block[7] = (float)(count + 1);
}

// Turns a draw list into the frame's triangles, for a surface of `width` by
// `height` logical pixels.
static void graphics_encode(GraphicsFrame *frame, const double *list, int64_t length, double width,
                            double height) {
    graphics_frame_reset(frame);
    int32_t flat = graphics_view(frame);  // 2D: no lights
    graphics_segment(frame, 0, 0, flat);
    GraphicsCamera camera;
    int32_t scene = -1;  // the 3D scene's uniforms, or -1 outside one
    int64_t at = 0;
#define GRAPHICS_NEED(count)                       \
    if ((count) < 0 || at + (count) > length) {    \
        frame->problem = "a draw list ends early"; \
        return;                                    \
    }
    while (at < length) {
        int operation = (int)list[at++];
        switch (operation) {
        case GRAPHICS_CLEAR:
            GRAPHICS_NEED(4);
            for (int index = 0; index < 4; index++) {
                frame->clear[index] = (float)list[at + index];
            }
            at += 4;
            break;
        case GRAPHICS_BEGIN_3D: {
            GRAPHICS_NEED(15);
            graphics_camera(&camera, list + at, width / height);
            scene = graphics_view(frame);
            float *block = frame->views + (size_t)scene * GRAPHICS_VIEW_FLOATS;
            block[0] = (float)list[at];
            block[1] = (float)list[at + 1];
            block[2] = (float)list[at + 2];
            block[3] = 1.0f;
            block[4] = (float)list[at + 12];
            block[5] = (float)list[at + 13];
            block[6] = (float)list[at + 14];
            at += 15;
            graphics_segment(frame, 1, 1, scene);
            break;
        }
        case GRAPHICS_END_3D:
            scene = -1;
            graphics_segment(frame, 0, 0, flat);
            break;
        case GRAPHICS_POLYGON: {
            GRAPHICS_NEED(16);
            int64_t count = (int64_t)list[at + 15];
            GRAPHICS_NEED(16 + 2 * count);
            if (scene < 0) {
                const double *points = list + at + 16;
                graphics_polygon_fill(frame, list + at, points, count, list + at + 6, width,
                                      height);
                graphics_polyline(frame, list + at, points, count, true, list[at + 14],
                                  list + at + 10, width, height);
            }
            at += 16 + 2 * count;
            break;
        }
        case GRAPHICS_RECTANGLE: {
            GRAPHICS_NEED(20);
            if (scene < 0) {
                int64_t count = 0;
                double *points = graphics_rounded(list + at + 15, list[at + 19], &count);
                graphics_polygon_fill(frame, list + at, points, count, list + at + 6, width,
                                      height);
                graphics_polyline(frame, list + at, points, count, true, list[at + 14],
                                  list + at + 10, width, height);
                free(points);
            }
            at += 20;
            break;
        }
        case GRAPHICS_ELLIPSE: {
            GRAPHICS_NEED(19);
            if (scene < 0) {
                const double *shape = list + at + 15;
                enum { SIDES = 64 };
                double points[2 * SIDES];
                for (int side = 0; side < SIDES; side++) {
                    double angle = 2.0 * 3.14159265358979323846 * side / SIDES;
                    points[2 * side] = shape[0] + shape[2] * cos(angle);
                    points[2 * side + 1] = shape[1] + shape[3] * sin(angle);
                }
                graphics_polygon_fill(frame, list + at, points, SIDES, list + at + 6, width,
                                      height);
                graphics_polyline(frame, list + at, points, SIDES, true, list[at + 14],
                                  list + at + 10, width, height);
            }
            at += 19;
            break;
        }
        case GRAPHICS_SPRITE: {
            GRAPHICS_NEED(19);
            if (scene < 0) {
                const GraphicsImage *image = graphics_frame_image(list[at + 10]);
                if (image != NULL) {
                    graphics_sprite(frame, list + at, list + at + 6, image, list + at + 11,
                                    list + at + 15, width, height);
                }
            }
            at += 19;
            break;
        }
        case GRAPHICS_LINE: {
            GRAPHICS_NEED(13);
            int64_t count = (int64_t)list[at + 12];
            GRAPHICS_NEED(13 + 2 * count);
            if (scene < 0) {
                graphics_polyline(frame, list + at, list + at + 13, count, list[at + 11] != 0.0,
                                  list[at + 10], list + at + 6, width, height);
            }
            at += 13 + 2 * count;
            break;
        }
        case GRAPHICS_BOX:
            GRAPHICS_NEED(28);
            if (scene >= 0) {
                GraphicsMaterial material = graphics_material(frame, list + at + 16);
                graphics_box(frame, &camera, list + at, &material, list[at + 25], list[at + 26],
                             list[at + 27]);
            }
            at += 28;
            break;
        case GRAPHICS_SPHERE:
            GRAPHICS_NEED(26);
            if (scene >= 0) {
                GraphicsMaterial material = graphics_material(frame, list + at + 16);
                graphics_sphere(frame, &camera, list + at, &material, list[at + 25]);
            }
            at += 26;
            break;
        case GRAPHICS_PLANE:
            GRAPHICS_NEED(27);
            if (scene >= 0) {
                GraphicsMaterial material = graphics_material(frame, list + at + 16);
                graphics_plane(frame, &camera, list + at, &material, list[at + 25],
                               list[at + 26]);
            }
            at += 27;
            break;
        case GRAPHICS_MESH: {
            GRAPHICS_NEED(26);
            int64_t count = (int64_t)list[at + 25];
            GRAPHICS_NEED(27 + 3 * count);
            int64_t triangles = (int64_t)list[at + 26 + 3 * count];
            GRAPHICS_NEED(27 + 3 * count + 3 * triangles);
            if (scene >= 0) {
                GraphicsMaterial material = graphics_material(frame, list + at + 16);
                graphics_mesh(frame, &camera, list + at, &material, list + at + 26, count,
                              list + at + 27 + 3 * count, triangles);
            }
            at += 27 + 3 * count + 3 * triangles;
            break;
        }
        case GRAPHICS_MODEL:
            GRAPHICS_NEED(22);
            if (scene >= 0) {
                frame->pick = (int32_t)list[at + 21];
                const GraphicsModel *model = graphics_frame_model(list[at + 20]);
                if (model != NULL) {
                    graphics_model(frame, &camera, list + at, list + at + 16, model);
                }
            }
            at += 22;
            break;
        case GRAPHICS_SUN:
            GRAPHICS_NEED(7);
            if (scene >= 0) {
                // Toward the light, as the shaders want it.
                double toward[3] = {-list[at], -list[at + 1], -list[at + 2]};
                graphics_normalize(toward);
                double intensity = list[at + 6];
                double position[4] = {toward[0], toward[1], toward[2], 0.0};
                double color[4] = {list[at + 3] * intensity, list[at + 4] * intensity,
                                   list[at + 5] * intensity, 0.0};
                graphics_light(frame, scene, position, color);
            }
            at += 7;
            break;
        case GRAPHICS_LAMP:
            GRAPHICS_NEED(21);
            if (scene >= 0) {
                const double *model = list + at;
                double intensity = list[at + 19];
                double position[4] = {model[12], model[13], model[14], 1.0};
                double color[4] = {list[at + 16] * intensity, list[at + 17] * intensity,
                                   list[at + 18] * intensity, list[at + 20]};
                graphics_light(frame, scene, position, color);
            }
            at += 21;
            break;
        case GRAPHICS_QUIT:
            frame->quit = 1;
            break;
        case GRAPHICS_TITLE: {
            GRAPHICS_NEED(1);
            int64_t count = (int64_t)list[at];
            GRAPHICS_NEED(1 + count);
            int64_t kept = count < (int64_t)sizeof frame->title - 1 ? count : (int64_t)sizeof frame->title - 1;
            for (int64_t index = 0; index < kept; index++) {
                frame->title[index] = (char)(int)list[at + 1 + index];
            }
            frame->title[kept] = '\0';
            frame->titled = 1;
            at += 1 + count;
            break;
        }
        default:
            frame->problem = "a draw list holds an unknown item";
            return;
        }
    }
#undef GRAPHICS_NEED
}

// ----- Events --------------------------------------------------------------------

// The app's handler: it answers an event (a line of text) with the frame to
// show, as a draw list, and sets the next handler while it runs.
static Closure *graphics_handler = NULL;
static Adapter1 graphics_adapter = NULL;
static List *graphics_list = NULL;  // the last frame's draw list
static List *graphics_images_pending = NULL;  // the images the handler gave
static GraphicsFrame graphics_frame;

// The images the draw list being made draws (`graphics_images` in
// Destrier), each a PNG or JPEG file; kept with the list the handler gives.
void destrier_graphics_images(List *images) {
    destrier_retain(images);
    if (graphics_images_pending != NULL) {
        destrier_release(graphics_images_pending);
    }
    graphics_images_pending = images;
}

// What is clicked at (`x`, `y`) of a surface of `width` by `height` logical
// pixels drawing `list` with `files` (`graphics_pick` in Destrier): the
// number of the nearest 3D solid there, as the draw list numbers the solids
// that take clicks, or -1 when none (or when the nearest takes none). The
// list is encoded as for drawing, then each 3D triangle facing the eye is
// tested where the GPU would draw it.
int64_t destrier_graphics_pick(List *list, List *files, double width, double height, double x,
                               double y) {
    static GraphicsFrame frame;
    List *kept = graphics_images_list;
    graphics_images_list = files;
    graphics_no_images = 1;
    frame.picking = 1;
    graphics_encode(&frame, (const double *)list->data, list->length,
                    width > 0 ? width : 1.0, height > 0 ? height : 1.0);
    graphics_no_images = 0;
    graphics_images_list = kept;
    int32_t found = -1;
    double nearest = 2.0;
    for (size_t index = 0; index < frame.segment_count; index++) {
        const GraphicsSegment *segment = &frame.segments[index];
        if (!segment->depth) {
            continue;
        }
        for (uint32_t first = segment->first; first + 2 < segment->first + segment->count;
             first += 3) {
            double corners[3][3];
            bool behind = false;
            for (int corner = 0; corner < 3; corner++) {
                const float *clip = frame.vertices + (size_t)(first + corner) * GRAPHICS_VERTEX_FLOATS;
                if (clip[3] <= 0.0f) {
                    behind = true;
                    break;
                }
                // To pixels, y down, and depth from 0 (near) to 1 (far).
                corners[corner][0] = (clip[0] / clip[3] + 1.0) / 2.0 * width;
                corners[corner][1] = (1.0 - clip[1] / clip[3]) / 2.0 * height;
                corners[corner][2] = clip[2] / clip[3];
            }
            if (behind) {
                continue;
            }
            const double *a = corners[0], *b = corners[1], *c = corners[2];
            // Facing the eye: counterclockwise with y up, so clockwise here.
            double area = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
            if (area >= 0) {
                continue;
            }
            double one = ((b[0] - x) * (c[1] - y) - (b[1] - y) * (c[0] - x)) / area;
            double two = ((c[0] - x) * (a[1] - y) - (c[1] - y) * (a[0] - x)) / area;
            double three = 1.0 - one - two;
            if (one < 0 || two < 0 || three < 0) {
                continue;
            }
            double depth = one * a[2] + two * b[2] + three * c[2];
            if (depth >= 0 && depth < nearest) {
                nearest = depth;
                found = frame.picks[first];
            }
        }
    }
    return found >= 0 ? found : -1;
}

#ifndef DESTRIER_WEB
// Lets go of the images and models read, and of the last frame (at the
// end of the program, so that they are not counted as leaks).
static void graphics_clear(void) {
    graphics_atlas_clear();
    for (size_t index = 0; index < graphics_models.count; index++) {
        GraphicsModel *model = &graphics_models.models[index];
        for (size_t part = 0; part < model->part_count; part++) {
            free(model->parts[part].corners);
            if (model->parts[part].texture != NULL) {
                destrier_release(model->parts[part].texture);
            }
        }
        free(model->parts);
        destrier_release((void *)model->bytes);
    }
    graphics_models.count = 0;
    List **lists[] = {&graphics_list, &graphics_images_list, &graphics_images_pending};
    for (size_t index = 0; index < sizeof lists / sizeof *lists; index++) {
        if (*lists[index] != NULL) {
            destrier_release(*lists[index]);
            *lists[index] = NULL;
        }
    }
    if (graphics_handler != NULL) {
        destrier_release(graphics_handler);
        graphics_handler = NULL;
    }
}
#endif

// Sets the handler of the next event (`graphics_next` in Destrier).
void destrier_graphics_next(Closure *handler, Adapter1 adapter) {
    destrier_retain(handler);
    Closure *previous = graphics_handler;
    graphics_handler = handler;
    graphics_adapter = adapter;
    if (previous != NULL) {
        destrier_release(previous);
    }
}

// Sends `event` to the app; its answer becomes the frame to show.
static void graphics_send(const char *event) {
    if (graphics_handler == NULL) {
        return;
    }
    String *argument = destrier_string_new(event, (int64_t)strlen(event));
    // The handler sets the next one while it runs: keep this one alive.
    Closure *handler = graphics_handler;
    destrier_retain(handler);
    List *result = NULL;
    graphics_adapter(handler, &argument, &result);
    destrier_release(handler);
    fflush(stdout);
    if (result != NULL) {
        if (graphics_list != NULL) {
            destrier_release(graphics_list);
        }
        graphics_list = result;
        if (graphics_images_list != NULL) {
            destrier_release(graphics_images_list);
        }
        graphics_images_list = graphics_images_pending;
        graphics_images_pending = NULL;
    }
}

static void graphics_encode_last(double width, double height) {
    if (graphics_list == NULL) {
        graphics_frame_reset(&graphics_frame);
        graphics_segment(&graphics_frame, 0, 0, graphics_view(&graphics_frame));
        return;
    }
    graphics_encode(&graphics_frame, (const double *)graphics_list->data, graphics_list->length,
                    width, height);
    if (graphics_frame.problem != NULL) {
        fprintf(stderr, "graphics: %s\n", graphics_frame.problem);
    }
}

// What `App.start()` gives: the window's title, its size in logical pixels,
// and whether the app wants an event every frame, one per line.
typedef struct GraphicsSettings {
    char title[256];
    int width;
    int height;
    int frames;
} GraphicsSettings;

static GraphicsSettings graphics_settings_read(String *text) {
    GraphicsSettings settings = {"Destrier", 800, 600, 0};
    const char *line = text->bytes;
    const char *end = text->bytes + text->length;
    int index = 0;
    while (line < end) {
        const char *stop = memchr(line, '\n', (size_t)(end - line));
        if (stop == NULL) {
            stop = end;
        }
        size_t length = (size_t)(stop - line);
        if (index == 0) {
            if (length >= sizeof settings.title) {
                length = sizeof settings.title - 1;
            }
            memcpy(settings.title, line, length);
            settings.title[length] = '\0';
        } else if (index == 1) {
            settings.width = atoi(line);
        } else if (index == 2) {
            settings.height = atoi(line);
        } else if (index == 3) {
            settings.frames = atoi(line);
        }
        index++;
        line = stop + 1;
    }
    if (settings.width <= 0) {
        settings.width = 800;
    }
    if (settings.height <= 0) {
        settings.height = 600;
    }
    return settings;
}

#ifdef DESTRIER_WEB

// ----- In a page ---------------------------------------------------------------
//
// `destrier.js` sees that the program started an app (`destrier_graphics_
// settings` gives its settings), then sends it events and reads each frame:
// the vertices and the segments, from this memory.

static GraphicsSettings graphics_web_settings;
static bool graphics_started = false;

void destrier_graphics_run(String *settings, Closure *handler, Adapter1 adapter) {
    graphics_web_settings = graphics_settings_read(settings);
    graphics_started = true;
    destrier_graphics_next(handler, adapter);
}

// The app's settings as text (title, width, height, frames), or "" when the
// program started no app.
__attribute__((export_name("destrier_graphics_settings"))) const char *
destrier_graphics_settings(void) {
    static char text[512];
    if (!graphics_started) {
        return "";
    }
    snprintf(text, sizeof text, "%s\n%d\n%d\n%d", graphics_web_settings.title,
             graphics_web_settings.width, graphics_web_settings.height,
             graphics_web_settings.frames);
    return text;
}

// Answers the event in `bytes` (from `destrier_page_buffer`, freed here), and
// encodes the frame for a canvas of `width` by `height` logical pixels. Gives
// the number of segments (or -1 for a malformed frame).
__attribute__((export_name("destrier_graphics_event"))) int32_t
destrier_graphics_event(char *bytes, int32_t length, double width, double height) {
    char *event = malloc((size_t)length + 1);
    memcpy(event, bytes, (size_t)length);
    event[length] = '\0';
    free(bytes);
    graphics_send(event);
    free(event);
    fflush(stderr);
    graphics_encode_last(width, height);
    return graphics_frame.problem != NULL ? -1 : (int32_t)graphics_frame.segment_count;
}

__attribute__((export_name("destrier_graphics_vertices"))) float *destrier_graphics_vertices(void) {
    return graphics_frame.vertices;
}

__attribute__((export_name("destrier_graphics_vertex_count"))) int32_t
destrier_graphics_vertex_count(void) {
    return (int32_t)graphics_frame.vertex_count;
}

__attribute__((export_name("destrier_graphics_segments"))) GraphicsSegment *
destrier_graphics_segments(void) {
    return graphics_frame.segments;
}

__attribute__((export_name("destrier_graphics_clear"))) float *destrier_graphics_clear(void) {
    return graphics_frame.clear;
}

// The scenes' uniforms (GRAPHICS_VIEW_FLOATS floats each), and how many.
__attribute__((export_name("destrier_graphics_views"))) float *destrier_graphics_views(void) {
    return graphics_frame.views;
}

__attribute__((export_name("destrier_graphics_view_count"))) int32_t
destrier_graphics_view_count(void) {
    return (int32_t)graphics_frame.view_count;
}

// The atlas's pixels (GRAPHICS_ATLAS squared, RGBA), or 0 before any image.
__attribute__((export_name("destrier_graphics_atlas"))) unsigned char *
destrier_graphics_atlas(void) {
    return graphics_atlas.pixels;
}

// The rows of the atlas changed since the last call, as top * 65536 +
// bottom (bottom excluded), or 0 when none did; the page copies them to its
// texture.
__attribute__((export_name("destrier_graphics_atlas_changed"))) int32_t
destrier_graphics_atlas_changed(void) {
    if (graphics_atlas.dirty_bottom <= graphics_atlas.dirty_top) {
        return 0;
    }
    int32_t changed = graphics_atlas.dirty_top * 65536 + graphics_atlas.dirty_bottom;
    graphics_atlas.dirty_top = GRAPHICS_ATLAS;
    graphics_atlas.dirty_bottom = 0;
    return changed;
}

// The title the last frame gave, or "" when it gave none.
__attribute__((export_name("destrier_graphics_title"))) const char *destrier_graphics_title(void) {
    return graphics_frame.titled ? graphics_frame.title : "";
}

#else

// ----- Natively: SDL3 and wgpu-native ----------------------------------------------

// The few SDL3 functions and event fields used, declared here (SDL's ABI is
// stable within version 3), so that building needs no SDL headers.
typedef struct SDLWindow SDLWindow;
typedef uint32_t SDLPropertiesID;
typedef union SDLEvent {
    uint32_t type;
    struct {
        uint32_t type, reserved;
        uint64_t timestamp;
        uint32_t window, which, scancode, key;
        uint16_t modifiers, raw;
        bool down, repeat;
    } key;
    struct {
        uint32_t type, reserved;
        uint64_t timestamp;
        uint32_t window, which, state;
        float x, y, moved_x, moved_y;
    } motion;
    struct {
        uint32_t type, reserved;
        uint64_t timestamp;
        uint32_t window, which;
        uint8_t button;
        bool down;
        uint8_t clicks, padding;
        float x, y;
    } button;
    struct {
        uint32_t type, reserved;
        uint64_t timestamp;
        uint32_t window;
        int32_t first, second;
    } window;
    uint8_t padding[128];
} SDLEvent;

enum {
    SDL_INIT_VIDEO_FLAG = 0x20,
    SDL_WINDOW_RESIZABLE_FLAG = 0x20,
    SDL_WINDOW_HIGH_PIXEL_DENSITY_FLAG = 0x2000,
    SDL_EVENT_QUIT_TYPE = 0x100,
    SDL_EVENT_WINDOW_RESIZED_TYPE = 0x206,
    SDL_EVENT_WINDOW_PIXEL_SIZE_CHANGED_TYPE = 0x207,
    SDL_EVENT_WINDOW_CLOSE_REQUESTED_TYPE = 0x210,
    SDL_EVENT_KEY_DOWN_TYPE = 0x300,
    SDL_EVENT_KEY_UP_TYPE = 0x301,
    SDL_EVENT_MOUSE_MOTION_TYPE = 0x400,
    SDL_EVENT_MOUSE_BUTTON_DOWN_TYPE = 0x401,
    SDL_EVENT_MOUSE_BUTTON_UP_TYPE = 0x402,
};

static struct {
    const char *problem;
    bool (*Init)(uint32_t flags);
    void (*Quit)(void);
    const char *(*GetError)(void);
    SDLWindow *(*CreateWindow)(const char *title, int width, int height, uint64_t flags);
    void (*DestroyWindow)(SDLWindow *window);
    bool (*GetWindowSize)(SDLWindow *window, int *width, int *height);
    bool (*GetWindowSizeInPixels)(SDLWindow *window, int *width, int *height);
    bool (*PollEvent)(SDLEvent *event);
    bool (*WaitEvent)(SDLEvent *event);
    SDLPropertiesID (*GetWindowProperties)(SDLWindow *window);
    void *(*GetPointerProperty)(SDLPropertiesID properties, const char *name, void *otherwise);
    int64_t (*GetNumberProperty)(SDLPropertiesID properties, const char *name, int64_t otherwise);
    const char *(*GetCurrentVideoDriver)(void);
    const char *(*GetKeyName)(uint32_t key);
    bool (*SetWindowTitle)(SDLWindow *window, const char *title);
    uint64_t (*GetTicksNS)(void);
    void *(*Metal_CreateView)(SDLWindow *window);
    void *(*Metal_GetLayer)(void *view);
} sdl;

#define GRAPHICS_WGPU_FUNCTIONS(X)            \
    X(CreateInstance)                         \
    X(InstanceRequestAdapter)                 \
    X(InstanceCreateSurface)                  \
    X(InstanceProcessEvents)                  \
    X(AdapterRequestDevice)                   \
    X(DeviceGetQueue)                         \
    X(DeviceCreateShaderModule)               \
    X(DeviceCreateRenderPipeline)             \
    X(DeviceCreateBuffer)                     \
    X(DeviceCreateTexture)                    \
    X(DeviceCreateCommandEncoder)             \
    X(DevicePoll)                             \
    X(SurfaceGetCapabilities)                 \
    X(SurfaceCapabilitiesFreeMembers)         \
    X(SurfaceConfigure)                       \
    X(SurfaceGetCurrentTexture)               \
    X(SurfacePresent)                         \
    X(TextureCreateView)                      \
    X(TextureRelease)                         \
    X(TextureViewRelease)                     \
    X(QueueWriteBuffer)                       \
    X(QueueSubmit)                            \
    X(CommandEncoderBeginRenderPass)          \
    X(CommandEncoderCopyTextureToBuffer)      \
    X(CommandEncoderFinish)                   \
    X(CommandEncoderRelease)                  \
    X(CommandBufferRelease)                   \
    X(RenderPassEncoderSetPipeline)           \
    X(RenderPassEncoderSetVertexBuffer)       \
    X(RenderPassEncoderDraw)                  \
    X(RenderPassEncoderEnd)                   \
    X(RenderPassEncoderRelease)               \
    X(BufferMapAsync)                         \
    X(BufferGetConstMappedRange)              \
    X(BufferUnmap)                            \
    X(BufferRelease)                          \
    X(ShaderModuleRelease)                    \
    X(DeviceCreateBindGroupLayout)            \
    X(DeviceCreatePipelineLayout)             \
    X(DeviceCreateBindGroup)                  \
    X(DeviceCreateSampler)                    \
    X(QueueWriteTexture)                      \
    X(RenderPassEncoderSetBindGroup)          \
    X(BindGroupRelease)

static struct {
    const char *problem;
#define GRAPHICS_WGPU_SLOT(name) WGPUProc##name name;
    GRAPHICS_WGPU_FUNCTIONS(GRAPHICS_WGPU_SLOT)
#undef GRAPHICS_WGPU_SLOT
} wgpu;

// Opens the first of `names` that loads: first in the folders listed in
// DESTRIER_GRAPHICS_LIBRARIES (separated by `:`), then beside the program,
// then where the system looks.
static void *graphics_open(const char *const *names) {
    char path[4096];
    char folders[4096] = "";
    const char *listed = getenv("DESTRIER_GRAPHICS_LIBRARIES");
    if (listed != NULL) {
        snprintf(folders, sizeof folders, "%s", listed);
    }
    char own[4096] = "";
#ifdef __linux__
    ssize_t length = readlink("/proc/self/exe", own, sizeof own - 1);
    if (length > 0) {
        own[length] = '\0';
        char *slash = strrchr(own, '/');
        if (slash != NULL) {
            *slash = '\0';
        }
    } else {
        own[0] = '\0';
    }
#endif
    if (own[0] != '\0') {
        size_t used = strlen(folders);
        snprintf(folders + used, sizeof folders - used, "%s%s", used > 0 ? ":" : "", own);
    }
    for (const char *const *name = names; *name != NULL; name++) {
        const char *folder = folders;
        while (*folder != '\0') {
            const char *end = strchr(folder, ':');
            size_t length = end != NULL ? (size_t)(end - folder) : strlen(folder);
            if (length > 0) {
                snprintf(path, sizeof path, "%.*s/%s", (int)length, folder, *name);
                void *library = dlopen(path, RTLD_NOW | RTLD_LOCAL);
                if (library != NULL) {
                    return library;
                }
            }
            folder += length;
            if (*folder == ':') {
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

static void graphics_load_sdl(void) {
    static const char *const names[] = {"libSDL3.so.0", "libSDL3.so", "libSDL3.0.dylib",
                                        "libSDL3.dylib", NULL};
    void *library = graphics_open(names);
    if (library == NULL) {
        sdl.problem = "graphics: cannot load SDL3 (libSDL3): install it, or set "
                      "DESTRIER_GRAPHICS_LIBRARIES to the folder that holds it";
        return;
    }
#define GRAPHICS_SDL(field, name)                              \
    *(void **)&sdl.field = dlsym(library, "SDL_" name);        \
    if (sdl.field == NULL) {                                   \
        sdl.problem = "graphics: SDL3 lacks SDL_" name;        \
        return;                                                \
    }
    GRAPHICS_SDL(Init, "Init")
    GRAPHICS_SDL(Quit, "Quit")
    GRAPHICS_SDL(GetError, "GetError")
    GRAPHICS_SDL(CreateWindow, "CreateWindow")
    GRAPHICS_SDL(DestroyWindow, "DestroyWindow")
    GRAPHICS_SDL(GetWindowSize, "GetWindowSize")
    GRAPHICS_SDL(GetWindowSizeInPixels, "GetWindowSizeInPixels")
    GRAPHICS_SDL(PollEvent, "PollEvent")
    GRAPHICS_SDL(WaitEvent, "WaitEvent")
    GRAPHICS_SDL(GetWindowProperties, "GetWindowProperties")
    GRAPHICS_SDL(GetPointerProperty, "GetPointerProperty")
    GRAPHICS_SDL(GetNumberProperty, "GetNumberProperty")
    GRAPHICS_SDL(GetCurrentVideoDriver, "GetCurrentVideoDriver")
    GRAPHICS_SDL(GetKeyName, "GetKeyName")
    GRAPHICS_SDL(SetWindowTitle, "SetWindowTitle")
    GRAPHICS_SDL(GetTicksNS, "GetTicksNS")
#undef GRAPHICS_SDL
    // Only on macOS.
    *(void **)&sdl.Metal_CreateView = dlsym(library, "SDL_Metal_CreateView");
    *(void **)&sdl.Metal_GetLayer = dlsym(library, "SDL_Metal_GetLayer");
}

static void graphics_load_wgpu(void) {
    static const char *const names[] = {"libwgpu_native.so", "libwgpu_native.dylib", NULL};
    void *library = graphics_open(names);
    if (library == NULL) {
        wgpu.problem = "graphics: cannot load wgpu-native (libwgpu_native): install it, or set "
                       "DESTRIER_GRAPHICS_LIBRARIES to the folder that holds it";
        return;
    }
#define GRAPHICS_WGPU_LOAD(name)                                   \
    *(void **)&wgpu.name = dlsym(library, "wgpu" #name);           \
    if (wgpu.name == NULL) {                                       \
        wgpu.problem = "graphics: wgpu-native lacks wgpu" #name;   \
        return;                                                    \
    }
    GRAPHICS_WGPU_FUNCTIONS(GRAPHICS_WGPU_LOAD)
#undef GRAPHICS_WGPU_LOAD
}

static WGPUStringView graphics_text(const char *text) {
    return (WGPUStringView){.data = text, .length = strlen(text)};
}

static _Noreturn void graphics_fail(const char *message) {
    fflush(stdout);
    fprintf(stderr, "%s\n", message);
    exit(1);
}

// The GPU's state: one device, the two pipelines (items with and without
// depth), the vertex buffer, the scenes' uniforms, the atlas, and the
// textures drawn into (4x multisampled, with depth).
static struct {
    WGPUInstance instance;
    WGPUAdapter adapter;
    WGPUDevice device;
    WGPUQueue queue;
    WGPUSurface surface;  // NULL when drawing off screen
    WGPUTextureFormat format;
    WGPUBindGroupLayout bindings;
    WGPURenderPipeline flat;
    WGPURenderPipeline deep;
    WGPUBuffer vertices;
    uint64_t vertex_size;
    WGPUBuffer uniforms;
    uint64_t uniform_size;
    WGPUTexture atlas;
    WGPUTextureView atlas_view;
    WGPUSampler sampler;
    WGPUBindGroup group;     // the uniforms, the atlas and its sampler
    uint32_t width, height;  // in pixels
    WGPUTexture color;       // multisampled
    WGPUTexture depth;
    WGPUTexture target;      // off screen only
} gpu;

#define GRAPHICS_SAMPLES 4

// The shaders, the same as in destrier.js. A vertex is already in clip
// space; 3D ones are lit here by their scene's lights (Blinn-Phong).
static const char graphics_shader[] =
    "struct Light { position: vec4f, color: vec4f }\n"
    "struct View { eye: vec4f, ambient: vec4f, lights: array<Light, 8> }\n"
    "@group(0) @binding(0) var<uniform> scene: View;\n"
    "@group(0) @binding(1) var atlas: texture_2d<f32>;\n"
    "@group(0) @binding(2) var atlas_sampler: sampler;\n"
    "struct Out {\n"
    "    @builtin(position) position: vec4f,\n"
    "    @location(0) color: vec4f,\n"
    "    @location(1) surface: vec4f,\n"
    "    @location(2) normal: vec4f,\n"
    "    @location(3) world: vec4f,\n"
    "}\n"
    "@vertex fn vertex_main(@location(0) position: vec4f, @location(1) color: vec4f,\n"
    "        @location(2) surface: vec4f, @location(3) normal: vec4f,\n"
    "        @location(4) world: vec4f) -> Out {\n"
    "    var out: Out;\n"
    "    out.position = position;\n"
    "    out.color = color;\n"
    "    out.surface = surface;\n"
    "    out.normal = normal;\n"
    "    out.world = world;\n"
    "    return out;\n"
    "}\n"
    "@fragment fn fragment_main(in: Out) -> @location(0) vec4f {\n"
    "    let sampled = textureSample(atlas, atlas_sampler, in.surface.xy);\n"
    "    let base = in.color * mix(vec4f(1.0), sampled, in.surface.z);\n"
    "    if (scene.eye.w < 0.5 || in.surface.w > 0.5) {\n"
    "        return base;\n"
    "    }\n"
    "    let normal = normalize(in.normal.xyz);\n"
    "    let to_eye = normalize(scene.eye.xyz - in.world.xyz);\n"
    "    var lit = scene.ambient.rgb * base.rgb;\n"
    "    let count = u32(scene.ambient.w);\n"
    "    for (var index = 0u; index < count; index++) {\n"
    "        let light = scene.lights[index];\n"
    "        var toward = light.position.xyz;\n"
    "        var strength = 1.0;\n"
    "        if (light.position.w > 0.5) {\n"
    "            let offset = light.position.xyz - in.world.xyz;\n"
    "            let distance = length(offset);\n"
    "            toward = offset / max(distance, 0.0001);\n"
    "            if (light.color.w > 0.0) {\n"
    "                let fade = clamp(1.0 - distance / light.color.w, 0.0, 1.0);\n"
    "                strength = fade * fade;\n"
    "            }\n"
    "        }\n"
    "        let diffuse = max(dot(normal, toward), 0.0);\n"
    "        var shine = 0.0;\n"
    "        if (diffuse > 0.0) {\n"
    "            let half_way = normalize(toward + to_eye);\n"
    "            shine = pow(max(dot(normal, half_way), 0.0), in.world.w) * in.normal.w;\n"
    "        }\n"
    "        lit += (base.rgb * diffuse + vec3f(shine)) * light.color.rgb * strength;\n"
    "    }\n"
    "    return vec4f(lit, base.a);\n"
    "}\n";

static void graphics_adapter_found(WGPURequestAdapterStatus status, WGPUAdapter adapter,
                                   WGPUStringView message, void *first, void *second) {
    (void)second;
    if (status == WGPURequestAdapterStatus_Success) {
        *(WGPUAdapter *)first = adapter;
    } else {
        fprintf(stderr, "graphics: no GPU adapter: %.*s\n", (int)message.length,
                message.data != NULL ? message.data : "");
        *(WGPUAdapter *)first = (WGPUAdapter)(uintptr_t)1;
    }
}

static void graphics_device_found(WGPURequestDeviceStatus status, WGPUDevice device,
                                  WGPUStringView message, void *first, void *second) {
    (void)second;
    if (status == WGPURequestDeviceStatus_Success) {
        *(WGPUDevice *)first = device;
    } else {
        fprintf(stderr, "graphics: no GPU device: %.*s\n", (int)message.length,
                message.data != NULL ? message.data : "");
        *(WGPUDevice *)first = (WGPUDevice)(uintptr_t)1;
    }
}

static void graphics_device_lost(WGPUDevice const *device, WGPUDeviceLostReason reason,
                                 WGPUStringView message, void *first, void *second) {
    (void)device, (void)first, (void)second;
    if (reason != WGPUDeviceLostReason_Destroyed && reason != WGPUDeviceLostReason_CallbackCancelled) {
        fprintf(stderr, "graphics: the GPU device was lost: %.*s\n", (int)message.length,
                message.data != NULL ? message.data : "");
    }
}

static void graphics_uncaptured(WGPUDevice const *device, WGPUErrorType type,
                                WGPUStringView message, void *first, void *second) {
    (void)device, (void)type, (void)first, (void)second;
    fprintf(stderr, "graphics: GPU error: %.*s\n", (int)message.length,
            message.data != NULL ? message.data : "");
}

static WGPURenderPipeline graphics_pipeline(WGPUShaderModule shader, WGPUPipelineLayout layout,
                                            bool depth) {
    WGPUVertexAttribute attributes[5];
    for (uint32_t index = 0; index < 5; index++) {
        attributes[index] = (WGPUVertexAttribute){
            .format = WGPUVertexFormat_Float32x4,
            .offset = 16 * index,
            .shaderLocation = index,
        };
    }
    WGPUVertexBufferLayout buffer = {
        .stepMode = WGPUVertexStepMode_Vertex,
        .arrayStride = GRAPHICS_VERTEX_FLOATS * sizeof(float),
        .attributeCount = 5,
        .attributes = attributes,
    };
    WGPUBlendState blend = {
        .color = {.operation = WGPUBlendOperation_Add,
                  .srcFactor = WGPUBlendFactor_SrcAlpha,
                  .dstFactor = WGPUBlendFactor_OneMinusSrcAlpha},
        .alpha = {.operation = WGPUBlendOperation_Add,
                  .srcFactor = WGPUBlendFactor_One,
                  .dstFactor = WGPUBlendFactor_OneMinusSrcAlpha},
    };
    WGPUColorTargetState target = {
        .format = gpu.format,
        .blend = &blend,
        .writeMask = WGPUColorWriteMask_All,
    };
    WGPUFragmentState fragment = {
        .module = shader,
        .entryPoint = graphics_text("fragment_main"),
        .targetCount = 1,
        .targets = &target,
    };
    WGPUDepthStencilState stencil = {
        .format = WGPUTextureFormat_Depth24Plus,
        .depthWriteEnabled = depth ? WGPUOptionalBool_True : WGPUOptionalBool_False,
        .depthCompare = depth ? WGPUCompareFunction_Less : WGPUCompareFunction_Always,
        .stencilFront = {.compare = WGPUCompareFunction_Always,
                         .failOp = WGPUStencilOperation_Keep,
                         .depthFailOp = WGPUStencilOperation_Keep,
                         .passOp = WGPUStencilOperation_Keep},
        .stencilBack = {.compare = WGPUCompareFunction_Always,
                        .failOp = WGPUStencilOperation_Keep,
                        .depthFailOp = WGPUStencilOperation_Keep,
                        .passOp = WGPUStencilOperation_Keep},
        .stencilReadMask = 0,
        .stencilWriteMask = 0,
    };
    WGPURenderPipelineDescriptor descriptor = {
        .label = graphics_text(depth ? "destrier 3d" : "destrier 2d"),
        .layout = layout,
        .vertex = {.module = shader,
                   .entryPoint = graphics_text("vertex_main"),
                   .bufferCount = 1,
                   .buffers = &buffer},
        .primitive = {.topology = WGPUPrimitiveTopology_TriangleList,
                      .stripIndexFormat = WGPUIndexFormat_Undefined,
                      .frontFace = WGPUFrontFace_CCW,
                      .cullMode = depth ? WGPUCullMode_Back : WGPUCullMode_None},
        .depthStencil = &stencil,
        .multisample = {.count = GRAPHICS_SAMPLES, .mask = 0xFFFFFFFF},
        .fragment = &fragment,
    };
    return wgpu.DeviceCreateRenderPipeline(gpu.device, &descriptor);
}

// The device, and the pipelines for `format`.
static void graphics_start_gpu(void) {
    WGPURequestAdapterOptions options = {
        .featureLevel = WGPUFeatureLevel_Core,
        .powerPreference = WGPUPowerPreference_HighPerformance,
        .compatibleSurface = gpu.surface,
    };
    WGPUAdapter adapter = NULL;
    wgpu.InstanceRequestAdapter(
        gpu.instance, &options,
        (WGPURequestAdapterCallbackInfo){.mode = WGPUCallbackMode_AllowSpontaneous,
                                         .callback = graphics_adapter_found,
                                         .userdata1 = &adapter});
    while (adapter == NULL) {
        wgpu.InstanceProcessEvents(gpu.instance);
    }
    if (adapter == (WGPUAdapter)(uintptr_t)1) {
        graphics_fail("graphics: no GPU to draw with (on Linux without one, install Mesa's "
                      "lavapipe: mesa-vulkan-drivers)");
    }
    gpu.adapter = adapter;
    WGPUDeviceDescriptor device_options = {
        .label = graphics_text("destrier"),
        .deviceLostCallbackInfo = {.mode = WGPUCallbackMode_AllowSpontaneous,
                                   .callback = graphics_device_lost},
        .uncapturedErrorCallbackInfo = {.callback = graphics_uncaptured},
    };
    WGPUDevice device = NULL;
    wgpu.AdapterRequestDevice(
        adapter, &device_options,
        (WGPURequestDeviceCallbackInfo){.mode = WGPUCallbackMode_AllowSpontaneous,
                                        .callback = graphics_device_found,
                                        .userdata1 = &device});
    while (device == NULL) {
        wgpu.InstanceProcessEvents(gpu.instance);
    }
    if (device == (WGPUDevice)(uintptr_t)1) {
        graphics_fail("graphics: the GPU refused to start");
    }
    gpu.device = device;
    gpu.queue = wgpu.DeviceGetQueue(device);
}

// The bindings (the uniforms of a scene, at an offset per scene; the
// atlas; its sampler), the atlas, and the two pipelines.
static void graphics_start_pipelines(void) {
    WGPUBindGroupLayoutEntry entries[3] = {
        {.binding = 0,
         .visibility = WGPUShaderStage_Fragment | WGPUShaderStage_Vertex,
         .buffer = {.type = WGPUBufferBindingType_Uniform,
                    .hasDynamicOffset = true,
                    .minBindingSize = GRAPHICS_VIEW_BYTES}},
        {.binding = 1,
         .visibility = WGPUShaderStage_Fragment,
         .texture = {.sampleType = WGPUTextureSampleType_Float,
                     .viewDimension = WGPUTextureViewDimension_2D}},
        {.binding = 2,
         .visibility = WGPUShaderStage_Fragment,
         .sampler = {.type = WGPUSamplerBindingType_Filtering}},
    };
    WGPUBindGroupLayoutDescriptor bindings = {.entryCount = 3, .entries = entries};
    gpu.bindings = wgpu.DeviceCreateBindGroupLayout(gpu.device, &bindings);
    WGPUPipelineLayoutDescriptor layout_descriptor = {.bindGroupLayoutCount = 1,
                                                      .bindGroupLayouts = &gpu.bindings};
    WGPUPipelineLayout layout = wgpu.DeviceCreatePipelineLayout(gpu.device, &layout_descriptor);
    WGPUTextureDescriptor atlas = {
        .usage = WGPUTextureUsage_TextureBinding | WGPUTextureUsage_CopyDst,
        .dimension = WGPUTextureDimension_2D,
        .size = {GRAPHICS_ATLAS, GRAPHICS_ATLAS, 1},
        .format = WGPUTextureFormat_RGBA8Unorm,
        .mipLevelCount = 1,
        .sampleCount = 1,
    };
    gpu.atlas = wgpu.DeviceCreateTexture(gpu.device, &atlas);
    gpu.atlas_view = wgpu.TextureCreateView(gpu.atlas, NULL);
    WGPUSamplerDescriptor sampler = {
        .addressModeU = WGPUAddressMode_ClampToEdge,
        .addressModeV = WGPUAddressMode_ClampToEdge,
        .addressModeW = WGPUAddressMode_ClampToEdge,
        .magFilter = WGPUFilterMode_Linear,
        .minFilter = WGPUFilterMode_Linear,
        .mipmapFilter = WGPUMipmapFilterMode_Nearest,
        .lodMinClamp = 0.0f,
        .lodMaxClamp = 32.0f,
        .maxAnisotropy = 1,
    };
    gpu.sampler = wgpu.DeviceCreateSampler(gpu.device, &sampler);
    WGPUShaderSourceWGSL source = {
        .chain = {.sType = WGPUSType_ShaderSourceWGSL},
        .code = graphics_text(graphics_shader),
    };
    WGPUShaderModuleDescriptor descriptor = {.nextInChain = &source.chain,
                                             .label = graphics_text("destrier")};
    WGPUShaderModule shader = wgpu.DeviceCreateShaderModule(gpu.device, &descriptor);
    gpu.flat = graphics_pipeline(shader, layout, false);
    gpu.deep = graphics_pipeline(shader, layout, true);
    wgpu.ShaderModuleRelease(shader);
}

// A buffer for `needed` bytes of `usage`, grown (doubling) when too small;
// gives whether it is new.
static bool graphics_buffer(WGPUBuffer *buffer, uint64_t *size, uint64_t needed,
                            WGPUBufferUsage usage) {
    if (needed <= *size) {
        return false;
    }
    if (*buffer != NULL) {
        wgpu.BufferRelease(*buffer);
    }
    uint64_t room = *size == 0 ? 65536 : *size;
    while (room < needed) {
        room *= 2;
    }
    WGPUBufferDescriptor descriptor = {.usage = usage | WGPUBufferUsage_CopyDst, .size = room};
    *buffer = wgpu.DeviceCreateBuffer(gpu.device, &descriptor);
    *size = room;
    return true;
}

// Copies the rows of the atlas that changed to its texture.
static void graphics_upload_atlas(void) {
    if (graphics_atlas.pixels == NULL || graphics_atlas.dirty_bottom <= graphics_atlas.dirty_top) {
        return;
    }
    uint32_t top = (uint32_t)graphics_atlas.dirty_top;
    uint32_t rows = (uint32_t)(graphics_atlas.dirty_bottom - graphics_atlas.dirty_top);
    WGPUTexelCopyTextureInfo destination = {
        .texture = gpu.atlas,
        .origin = {0, top, 0},
        .aspect = WGPUTextureAspect_All,
    };
    WGPUTexelCopyBufferLayout layout = {
        .bytesPerRow = GRAPHICS_ATLAS * 4,
        .rowsPerImage = rows,
    };
    WGPUExtent3D size = {GRAPHICS_ATLAS, rows, 1};
    wgpu.QueueWriteTexture(gpu.queue, &destination,
                           graphics_atlas.pixels + (size_t)top * GRAPHICS_ATLAS * 4,
                           (size_t)rows * GRAPHICS_ATLAS * 4, &layout, &size);
    graphics_atlas.dirty_top = GRAPHICS_ATLAS;
    graphics_atlas.dirty_bottom = 0;
}

// The multisampled color and depth textures for the current size.
static void graphics_size_textures(void) {
    if (gpu.color != NULL) {
        wgpu.TextureRelease(gpu.color);
        wgpu.TextureRelease(gpu.depth);
    }
    WGPUTextureDescriptor color = {
        .usage = WGPUTextureUsage_RenderAttachment,
        .dimension = WGPUTextureDimension_2D,
        .size = {gpu.width, gpu.height, 1},
        .format = gpu.format,
        .mipLevelCount = 1,
        .sampleCount = GRAPHICS_SAMPLES,
    };
    gpu.color = wgpu.DeviceCreateTexture(gpu.device, &color);
    WGPUTextureDescriptor depth = color;
    depth.format = WGPUTextureFormat_Depth24Plus;
    gpu.depth = wgpu.DeviceCreateTexture(gpu.device, &depth);
    if (gpu.surface == NULL) {
        if (gpu.target != NULL) {
            wgpu.TextureRelease(gpu.target);
        }
        WGPUTextureDescriptor target = color;
        target.usage = WGPUTextureUsage_RenderAttachment | WGPUTextureUsage_CopySrc;
        target.sampleCount = 1;
        gpu.target = wgpu.DeviceCreateTexture(gpu.device, &target);
    } else {
        WGPUSurfaceConfiguration configuration = {
            .device = gpu.device,
            .format = gpu.format,
            .usage = WGPUTextureUsage_RenderAttachment,
            .width = gpu.width,
            .height = gpu.height,
            .alphaMode = WGPUCompositeAlphaMode_Auto,
            .presentMode = WGPUPresentMode_Fifo,
        };
        wgpu.SurfaceConfigure(gpu.surface, &configuration);
    }
}

// Draws the encoded frame into `view` (the window's next image, or the
// off-screen target).
static void graphics_draw(WGPUTextureView view) {
    GraphicsFrame *frame = &graphics_frame;
    uint64_t needed = frame->vertex_count * GRAPHICS_VERTEX_FLOATS * sizeof(float);
    graphics_buffer(&gpu.vertices, &gpu.vertex_size, needed, WGPUBufferUsage_Vertex);
    if (needed > 0) {
        wgpu.QueueWriteBuffer(gpu.queue, gpu.vertices, 0, frame->vertices, needed);
    }
    uint64_t uniforms = frame->view_count * GRAPHICS_VIEW_FLOATS * sizeof(float);
    if (graphics_buffer(&gpu.uniforms, &gpu.uniform_size, uniforms, WGPUBufferUsage_Uniform) ||
        gpu.group == NULL) {
        if (gpu.group != NULL) {
            wgpu.BindGroupRelease(gpu.group);
        }
        WGPUBindGroupEntry entries[3] = {
            {.binding = 0,
             .buffer = gpu.uniforms,
             .offset = 0,
             .size = GRAPHICS_VIEW_BYTES},
            {.binding = 1, .textureView = gpu.atlas_view},
            {.binding = 2, .sampler = gpu.sampler},
        };
        WGPUBindGroupDescriptor descriptor = {
            .layout = gpu.bindings, .entryCount = 3, .entries = entries};
        gpu.group = wgpu.DeviceCreateBindGroup(gpu.device, &descriptor);
    }
    wgpu.QueueWriteBuffer(gpu.queue, gpu.uniforms, 0, frame->views, uniforms);
    graphics_upload_atlas();
    WGPUTextureView color = wgpu.TextureCreateView(gpu.color, NULL);
    WGPUTextureView depth = wgpu.TextureCreateView(gpu.depth, NULL);
    WGPUCommandEncoder encoder = wgpu.DeviceCreateCommandEncoder(gpu.device, NULL);
    for (size_t index = 0; index < frame->segment_count; index++) {
        GraphicsSegment *segment = &frame->segments[index];
        bool first = index == 0;
        if (!first && segment->count == 0 && !segment->clear_depth) {
            continue;
        }
        WGPURenderPassColorAttachment attachment = {
            .view = color,
            .depthSlice = WGPU_DEPTH_SLICE_UNDEFINED,
            .resolveTarget = view,
            .loadOp = first ? WGPULoadOp_Clear : WGPULoadOp_Load,
            .storeOp = WGPUStoreOp_Store,
            .clearValue = {frame->clear[0], frame->clear[1], frame->clear[2], frame->clear[3]},
        };
        WGPURenderPassDepthStencilAttachment depth_attachment = {
            .view = depth,
            .depthLoadOp = first || segment->clear_depth ? WGPULoadOp_Clear : WGPULoadOp_Load,
            .depthStoreOp = WGPUStoreOp_Store,
            .depthClearValue = 1.0f,
            .stencilLoadOp = WGPULoadOp_Undefined,
            .stencilStoreOp = WGPUStoreOp_Undefined,
        };
        WGPURenderPassDescriptor descriptor = {
            .colorAttachmentCount = 1,
            .colorAttachments = &attachment,
            .depthStencilAttachment = &depth_attachment,
        };
        WGPURenderPassEncoder pass = wgpu.CommandEncoderBeginRenderPass(encoder, &descriptor);
        if (segment->count > 0) {
            wgpu.RenderPassEncoderSetPipeline(pass, segment->depth ? gpu.deep : gpu.flat);
            uint32_t offset = (uint32_t)(segment->view * GRAPHICS_VIEW_FLOATS * sizeof(float));
            wgpu.RenderPassEncoderSetBindGroup(pass, 0, gpu.group, 1, &offset);
            wgpu.RenderPassEncoderSetVertexBuffer(pass, 0, gpu.vertices, 0, gpu.vertex_size);
            wgpu.RenderPassEncoderDraw(pass, segment->count, 1, segment->first, 0);
        }
        wgpu.RenderPassEncoderEnd(pass);
        wgpu.RenderPassEncoderRelease(pass);
    }
    WGPUCommandBuffer commands = wgpu.CommandEncoderFinish(encoder, NULL);
    wgpu.QueueSubmit(gpu.queue, 1, &commands);
    wgpu.CommandBufferRelease(commands);
    wgpu.CommandEncoderRelease(encoder);
    wgpu.TextureViewRelease(color);
    wgpu.TextureViewRelease(depth);
}

// ----- PNG, for captured frames ----------------------------------------------------

static uint32_t graphics_crc_table[256];

static uint32_t graphics_crc(uint32_t crc, const unsigned char *bytes, size_t length) {
    if (graphics_crc_table[1] == 0) {
        for (uint32_t index = 0; index < 256; index++) {
            uint32_t value = index;
            for (int bit = 0; bit < 8; bit++) {
                value = value & 1 ? 0xEDB88320u ^ (value >> 1) : value >> 1;
            }
            graphics_crc_table[index] = value;
        }
    }
    crc = ~crc;
    for (size_t index = 0; index < length; index++) {
        crc = graphics_crc_table[(crc ^ bytes[index]) & 0xFF] ^ (crc >> 8);
    }
    return ~crc;
}

static void graphics_big_endian(unsigned char *out, uint32_t value) {
    out[0] = (unsigned char)(value >> 24);
    out[1] = (unsigned char)(value >> 16);
    out[2] = (unsigned char)(value >> 8);
    out[3] = (unsigned char)value;
}

static void graphics_chunk(FILE *file, const char *type, const unsigned char *data, size_t length) {
    unsigned char head[8];
    graphics_big_endian(head, (uint32_t)length);
    memcpy(head + 4, type, 4);
    fwrite(head, 1, 8, file);
    fwrite(data, 1, length, file);
    uint32_t crc = graphics_crc(0, head + 4, 4);
    crc = graphics_crc(crc, data, length);
    unsigned char tail[4];
    graphics_big_endian(tail, crc);
    fwrite(tail, 1, 4, file);
}

// An RGBA image as a PNG, its pixels stored without compression.
static bool graphics_write_png(const char *path, const unsigned char *pixels, uint32_t width,
                               uint32_t height) {
    FILE *file = fopen(path, "wb");
    if (file == NULL) {
        return false;
    }
    fwrite("\x89PNG\r\n\x1a\n", 1, 8, file);
    unsigned char header[13];
    graphics_big_endian(header, width);
    graphics_big_endian(header + 4, height);
    header[8] = 8;   // bits per channel
    header[9] = 6;   // RGBA
    header[10] = header[11] = header[12] = 0;
    graphics_chunk(file, "IHDR", header, 13);
    size_t row = (size_t)width * 4 + 1;
    size_t raw = row * height;
    size_t blocks = (raw + 65534) / 65535;
    size_t size = 2 + raw + blocks * 5 + 4;
    unsigned char *data = malloc(size);
    size_t at = 0;
    data[at++] = 0x78;
    data[at++] = 0x01;
    uint32_t first = 1, second = 0;
    size_t done = 0;
    // The rows, each after its filter byte (0: none), cut into stored blocks.
    unsigned char *rows = malloc(raw);
    for (uint32_t y = 0; y < height; y++) {
        rows[y * row] = 0;
        memcpy(rows + y * row + 1, pixels + (size_t)y * width * 4, (size_t)width * 4);
    }
    while (done < raw) {
        size_t length = raw - done > 65535 ? 65535 : raw - done;
        data[at++] = done + length == raw ? 1 : 0;
        data[at++] = (unsigned char)(length & 0xFF);
        data[at++] = (unsigned char)(length >> 8);
        data[at++] = (unsigned char)(~length & 0xFF);
        data[at++] = (unsigned char)((~length >> 8) & 0xFF);
        memcpy(data + at, rows + done, length);
        for (size_t index = 0; index < length; index++) {
            first = (first + rows[done + index]) % 65521;
            second = (second + first) % 65521;
        }
        at += length;
        done += length;
    }
    graphics_big_endian(data + at, (second << 16) | first);
    at += 4;
    graphics_chunk(file, "IDAT", data, at);
    graphics_chunk(file, "IEND", NULL, 0);
    free(rows);
    free(data);
    return fclose(file) == 0;
}

static void graphics_mapped(WGPUMapAsyncStatus status, WGPUStringView message, void *first,
                            void *second) {
    (void)message, (void)second;
    *(int *)first = status == WGPUMapAsyncStatus_Success ? 1 : -1;
}

// Draws the frame off screen and writes it to `path`.
static void graphics_capture(const char *path) {
    WGPUTextureView view = wgpu.TextureCreateView(gpu.target, NULL);
    graphics_draw(view);
    wgpu.TextureViewRelease(view);
    uint32_t row = (gpu.width * 4 + 255) / 256 * 256;
    WGPUBufferDescriptor descriptor = {
        .usage = WGPUBufferUsage_CopyDst | WGPUBufferUsage_MapRead,
        .size = (uint64_t)row * gpu.height,
    };
    WGPUBuffer buffer = wgpu.DeviceCreateBuffer(gpu.device, &descriptor);
    WGPUCommandEncoder encoder = wgpu.DeviceCreateCommandEncoder(gpu.device, NULL);
    WGPUTexelCopyTextureInfo source = {.texture = gpu.target, .aspect = WGPUTextureAspect_All};
    WGPUTexelCopyBufferInfo destination = {
        .layout = {.offset = 0, .bytesPerRow = row, .rowsPerImage = gpu.height},
        .buffer = buffer,
    };
    WGPUExtent3D size = {gpu.width, gpu.height, 1};
    wgpu.CommandEncoderCopyTextureToBuffer(encoder, &source, &destination, &size);
    WGPUCommandBuffer commands = wgpu.CommandEncoderFinish(encoder, NULL);
    wgpu.QueueSubmit(gpu.queue, 1, &commands);
    wgpu.CommandBufferRelease(commands);
    wgpu.CommandEncoderRelease(encoder);
    int mapped = 0;
    wgpu.BufferMapAsync(buffer, WGPUMapMode_Read, 0, descriptor.size,
                        (WGPUBufferMapCallbackInfo){.mode = WGPUCallbackMode_AllowSpontaneous,
                                                    .callback = graphics_mapped,
                                                    .userdata1 = &mapped});
    while (mapped == 0) {
        wgpu.DevicePoll(gpu.device, true, NULL);
    }
    if (mapped < 0) {
        graphics_fail("graphics: cannot read the frame back from the GPU");
    }
    const unsigned char *bytes = wgpu.BufferGetConstMappedRange(buffer, 0, descriptor.size);
    unsigned char *pixels = malloc((size_t)gpu.width * gpu.height * 4);
    for (uint32_t y = 0; y < gpu.height; y++) {
        memcpy(pixels + (size_t)y * gpu.width * 4, bytes + (size_t)y * row, (size_t)gpu.width * 4);
    }
    wgpu.BufferUnmap(buffer);
    wgpu.BufferRelease(buffer);
    if (!graphics_write_png(path, pixels, gpu.width, gpu.height)) {
        free(pixels);
        graphics_fail("graphics: cannot write the captured frame");
    }
    free(pixels);
}

// The name an event gives a key: "Left", "Space", "Enter", "a", "7"...
static void graphics_key_name(uint32_t key, char *out, size_t room) {
    const char *name = sdl.GetKeyName(key);
    if (name == NULL || name[0] == '\0') {
        snprintf(out, room, "Unknown");
        return;
    }
    if (name[1] == '\0') {
        char letter = name[0];
        if (letter >= 'A' && letter <= 'Z') {
            letter = (char)(letter - 'A' + 'a');
        }
        snprintf(out, room, "%c", letter);
        return;
    }
    static const char *const renamed[][2] = {
        {"Return", "Enter"},     {"Left Shift", "Shift"}, {"Right Shift", "Shift"},
        {"Left Ctrl", "Control"}, {"Right Ctrl", "Control"}, {"Left Alt", "Alt"},
        {"Right Alt", "Alt"},     {"Left GUI", "Meta"},    {"Right GUI", "Meta"},
    };
    for (size_t index = 0; index < sizeof renamed / sizeof renamed[0]; index++) {
        if (strcmp(name, renamed[index][0]) == 0) {
            snprintf(out, room, "%s", renamed[index][1]);
            return;
        }
    }
    snprintf(out, room, "%s", name);
}

void destrier_graphics_run(String *text, Closure *handler, Adapter1 adapter) {
    GraphicsSettings settings = graphics_settings_read(text);
    destrier_graphics_next(handler, adapter);
    const char *capture = getenv("DESTRIER_GRAPHICS_CAPTURE");
    graphics_load_wgpu();
    if (wgpu.problem != NULL) {
        graphics_fail(wgpu.problem);
    }
    char event[512];
    gpu.instance = wgpu.CreateInstance(NULL);
    if (capture != NULL && capture[0] != '\0') {
        // Off screen: the size as given, one pixel per logical pixel.
        gpu.format = WGPUTextureFormat_RGBA8Unorm;
        gpu.width = (uint32_t)settings.width;
        gpu.height = (uint32_t)settings.height;
        graphics_start_gpu();
        graphics_start_pipelines();
        graphics_size_textures();
        snprintf(event, sizeof event, "start\n%d\n%d", settings.width, settings.height);
        graphics_send(event);
        const char *count = getenv("DESTRIER_GRAPHICS_FRAMES");
        int frames = count != NULL ? atoi(count) : 0;
        for (int index = 0; index < frames && settings.frames; index++) {
            snprintf(event, sizeof event, "frame\n%.17g\n%d\n%d", 1.0 / 60.0, settings.width,
                     settings.height);
            graphics_send(event);
        }
        graphics_encode_last(settings.width, settings.height);
        if (graphics_frame.problem != NULL) {
            exit(1);
        }
        graphics_capture(capture);
        return;
    }
    graphics_load_sdl();
    if (sdl.problem != NULL) {
        graphics_fail(sdl.problem);
    }
    if (!sdl.Init(SDL_INIT_VIDEO_FLAG)) {
        fprintf(stderr, "graphics: cannot open a window: %s\n", sdl.GetError());
        exit(1);
    }
    SDLWindow *window =
        sdl.CreateWindow(settings.title, settings.width, settings.height,
                         SDL_WINDOW_RESIZABLE_FLAG | SDL_WINDOW_HIGH_PIXEL_DENSITY_FLAG);
    if (window == NULL) {
        fprintf(stderr, "graphics: cannot open a window: %s\n", sdl.GetError());
        exit(1);
    }
    // The window's surface, by the system's kind of window.
    const char *driver = sdl.GetCurrentVideoDriver();
    SDLPropertiesID properties = sdl.GetWindowProperties(window);
    WGPUSurfaceSourceXlibWindow xlib = {.chain = {.sType = WGPUSType_SurfaceSourceXlibWindow}};
    WGPUSurfaceSourceWaylandSurface wayland = {
        .chain = {.sType = WGPUSType_SurfaceSourceWaylandSurface}};
    WGPUSurfaceSourceMetalLayer metal = {.chain = {.sType = WGPUSType_SurfaceSourceMetalLayer}};
    WGPUSurfaceDescriptor surface = {.label = graphics_text("destrier")};
    if (driver != NULL && strcmp(driver, "x11") == 0) {
        xlib.display = sdl.GetPointerProperty(properties, "SDL.window.x11.display", NULL);
        xlib.window = (uint64_t)sdl.GetNumberProperty(properties, "SDL.window.x11.window", 0);
        surface.nextInChain = &xlib.chain;
    } else if (driver != NULL && strcmp(driver, "wayland") == 0) {
        wayland.display = sdl.GetPointerProperty(properties, "SDL.window.wayland.display", NULL);
        wayland.surface = sdl.GetPointerProperty(properties, "SDL.window.wayland.surface", NULL);
        surface.nextInChain = &wayland.chain;
    } else if (driver != NULL && strcmp(driver, "cocoa") == 0 && sdl.Metal_CreateView != NULL) {
        metal.layer = sdl.Metal_GetLayer(sdl.Metal_CreateView(window));
        surface.nextInChain = &metal.chain;
    } else {
        fprintf(stderr, "graphics: cannot draw in a window of `%s`\n",
                driver != NULL ? driver : "this system");
        exit(1);
    }
    gpu.surface = wgpu.InstanceCreateSurface(gpu.instance, &surface);
    graphics_start_gpu();
    WGPUSurfaceCapabilities capabilities = {0};
    wgpu.SurfaceGetCapabilities(gpu.surface, gpu.adapter, &capabilities);
    // Colors are given in sRGB and blended as given, as a browser's canvas
    // does: a plain (not sRGB) format.
    gpu.format = capabilities.formatCount > 0 ? capabilities.formats[0] : WGPUTextureFormat_BGRA8Unorm;
    for (size_t index = 0; index < capabilities.formatCount; index++) {
        if (capabilities.formats[index] == WGPUTextureFormat_BGRA8Unorm ||
            capabilities.formats[index] == WGPUTextureFormat_RGBA8Unorm) {
            gpu.format = capabilities.formats[index];
            break;
        }
    }
    wgpu.SurfaceCapabilitiesFreeMembers(capabilities);
    graphics_start_pipelines();
    int pixel_width = 0, pixel_height = 0, width = 0, height = 0;
    sdl.GetWindowSizeInPixels(window, &pixel_width, &pixel_height);
    sdl.GetWindowSize(window, &width, &height);
    gpu.width = (uint32_t)pixel_width;
    gpu.height = (uint32_t)pixel_height;
    graphics_size_textures();
    snprintf(event, sizeof event, "start\n%d\n%d", width, height);
    graphics_send(event);
    uint64_t last = sdl.GetTicksNS();
    bool running = true;
    bool changed = true;
    while (running) {
        SDLEvent happened;
        // An app without frame events sleeps until something happens.
        bool waiting = !settings.frames && !changed;
        while (waiting ? sdl.WaitEvent(&happened) : sdl.PollEvent(&happened)) {
            waiting = false;
            char key[64];
            event[0] = '\0';
            switch (happened.type) {
            case SDL_EVENT_QUIT_TYPE:
            case SDL_EVENT_WINDOW_CLOSE_REQUESTED_TYPE:
                running = false;
                break;
            case SDL_EVENT_WINDOW_RESIZED_TYPE:
            case SDL_EVENT_WINDOW_PIXEL_SIZE_CHANGED_TYPE:
                sdl.GetWindowSizeInPixels(window, &pixel_width, &pixel_height);
                sdl.GetWindowSize(window, &width, &height);
                if ((uint32_t)pixel_width != gpu.width || (uint32_t)pixel_height != gpu.height) {
                    gpu.width = (uint32_t)pixel_width;
                    gpu.height = (uint32_t)pixel_height;
                    if (gpu.width > 0 && gpu.height > 0) {
                        graphics_size_textures();
                    }
                    snprintf(event, sizeof event, "resize\n%d\n%d", width, height);
                }
                break;
            case SDL_EVENT_KEY_DOWN_TYPE:
            case SDL_EVENT_KEY_UP_TYPE:
                if (happened.key.repeat) {
                    break;
                }
                graphics_key_name(happened.key.key, key, sizeof key);
                snprintf(event, sizeof event, "%s\n%s",
                         happened.type == SDL_EVENT_KEY_DOWN_TYPE ? "key_down" : "key_up", key);
                break;
            case SDL_EVENT_MOUSE_MOTION_TYPE:
                snprintf(event, sizeof event, "pointer_move\n%.9g\n%.9g", happened.motion.x,
                         happened.motion.y);
                break;
            case SDL_EVENT_MOUSE_BUTTON_DOWN_TYPE:
            case SDL_EVENT_MOUSE_BUTTON_UP_TYPE:
                snprintf(event, sizeof event, "%s\n%.9g\n%.9g\n%d",
                         happened.type == SDL_EVENT_MOUSE_BUTTON_DOWN_TYPE ? "pointer_down"
                                                                           : "pointer_up",
                         happened.button.x, happened.button.y, happened.button.button);
                break;
            default:
                break;
            }
            if (event[0] != '\0') {
                graphics_send(event);
                changed = true;
            }
        }
        if (!running) {
            break;
        }
        uint64_t now = sdl.GetTicksNS();
        if (settings.frames) {
            snprintf(event, sizeof event, "frame\n%.17g\n%d\n%d", (double)(now - last) / 1e9,
                     width, height);
            graphics_send(event);
            changed = true;
        }
        last = now;
        if (!changed || gpu.width == 0 || gpu.height == 0) {
            continue;
        }
        changed = false;
        graphics_encode_last(width, height);
        if (graphics_frame.titled) {
            sdl.SetWindowTitle(window, graphics_frame.title);
        }
        if (graphics_frame.quit) {
            break;
        }
        WGPUSurfaceTexture next = {0};
        wgpu.SurfaceGetCurrentTexture(gpu.surface, &next);
        if (next.status != WGPUSurfaceGetCurrentTextureStatus_SuccessOptimal &&
            next.status != WGPUSurfaceGetCurrentTextureStatus_SuccessSuboptimal) {
            if (next.texture != NULL) {
                wgpu.TextureRelease(next.texture);
            }
            graphics_size_textures();
            changed = true;
            continue;
        }
        WGPUTextureView view = wgpu.TextureCreateView(next.texture, NULL);
        graphics_draw(view);
        wgpu.SurfacePresent(gpu.surface);
        wgpu.TextureViewRelease(view);
        wgpu.TextureRelease(next.texture);
    }
    sdl.DestroyWindow(window);
    sdl.Quit();
}

#endif
