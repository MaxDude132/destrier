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

#ifdef DESTRIER_SOUND_PLAYER
// A captured app's sound, moved on with its frames, and paused while the
// app is hidden (sound.c, after this file).
static void sound_advance(double seconds);
static void sound_pause(bool paused);
#endif

#ifndef DESTRIER_WEB
#ifndef DESTRIER_WINDOWS
#include <dlfcn.h>
#include <spawn.h>
#include <sys/wait.h>
#endif
#include "webgpu/wgpu.h"
// wgpu-native's own functions have no proc types in its header.
typedef WGPUBool (*WGPUProcDevicePoll)(WGPUDevice device, WGPUBool wait,
                                       WGPUSubmissionIndex const *index);
#endif

// The fonts, glyphs and atlas are shared: measuring text (`text_size`,
// which a program may call from many threads of its pool at once) and
// picking take this lock. (A page runs on one thread.)
#ifndef DESTRIER_WEB
static pthread_mutex_t graphics_shared_lock = PTHREAD_MUTEX_INITIALIZER;
#define GRAPHICS_SHARED_LOCK() pthread_mutex_lock(&graphics_shared_lock)
#define GRAPHICS_SHARED_UNLOCK() pthread_mutex_unlock(&graphics_shared_lock)
#else
#define GRAPHICS_SHARED_LOCK() ((void)0)
#define GRAPHICS_SHARED_UNLOCK() ((void)0)
#endif

#define STB_IMAGE_IMPLEMENTATION
#define STB_IMAGE_STATIC
#define STBI_ONLY_PNG
#define STBI_ONLY_JPEG
// (GIF for the `images` module alone, which then uses this one.)
#ifdef DESTRIER_IMAGES
#define STBI_ONLY_GIF
#endif
#define STBI_NO_STDIO
#define STBI_NO_THREAD_LOCALS
#define STBI_NO_SIMD
#define STBI_ASSERT(x) ((void)0)
#include "stb/stb_image.h"

#define CGLTF_IMPLEMENTATION
#include "stb/cgltf.h"

#define STB_TRUETYPE_IMPLEMENTATION
#define STBTT_STATIC
#define STBTT_assert(x) ((void)0)
#include "stb/stb_truetype.h"
// graphics_default_font: DejaVu Sans, cut down (runtime/fonts), written as
// a C array by the driver.
#include "fonts/default_font.h"

// ----- The encoder -------------------------------------------------------------

// What each item of a draw list starts with. A 2D transform is 6 numbers
// (a b c d e f: x' = a x + c y + e, y' = b x + d y + f, in logical pixels); a
// stroke is a color (4) and a width, drawn when the width is above 0; a
// material is a color (4), specular (or metalness), shininess (or roughness),
// flags (GRAPHICS_EMISSIVE...), an image's index (-1 for none) and the
// solid's number for clicks (-1 when it takes none); a pose is where a solid
// is (3), how it is turned (3, radians around x, y, then z) and its scale.
enum {
    GRAPHICS_CLEAR = 1,       // r g b a
    GRAPHICS_BEGIN_3D = 2,    // eye(3) target(3) up(3) fov near far sky(3) ground(3) fog(5: a color,
                              // near, far; far 0 for none) exposure (0: not filmic) shadows (how
                              // many metres they cover; 0 for none)
    GRAPHICS_END_3D = 3,
    GRAPHICS_AREA_3D = 5,     // left top width height: the part of the surface the next 3D scene fills
    // A stroke is color(4) width; a dash is count lengths(count), on and
    // off in turn (none: solid).
    GRAPHICS_POLYGON = 10,    // transform fill(4) stroke(5) count points(2 * count) dash
    GRAPHICS_RECTANGLE = 11,  // transform fill(4) stroke(5) x y width height radius dash
    GRAPHICS_ELLIPSE = 12,    // transform fill(4) stroke(5) x y radius_x radius_y dash
    GRAPHICS_SPRITE = 13,     // transform tint(4) image x y width height part(4) smooth flip_x flip_y
                              // count swaps(8 * count: a color, then its new color)
    GRAPHICS_LINE = 14,       // transform color(4) width closed count points(2 * count) dash
    GRAPHICS_TEXT = 15,       // transform color(4) font size width align line_height slant spacing crisp x y
                              // count bytes(count)
    GRAPHICS_CLIP = 16,       // transform x y width height radius: 2D items until UNCLIP drawn only inside
    GRAPHICS_UNCLIP = 17,
    GRAPHICS_GRADIENT = 18,   // transform x y width height radius angle radial cx cy count
                              // colors(4 * count) stops(count)
    GRAPHICS_SHADOW = 19,     // color(4) x y blur: a soft shadow under the next polygon,
                              // rectangle, ellipse or text
    GRAPHICS_BOX = 20,        // pose material width height depth corner_radius
    GRAPHICS_SPHERE = 21,     // pose material radius sides
    GRAPHICS_PLANE = 22,      // pose material width depth
    GRAPHICS_MESH = 23,       // pose material smooth count points(3 * count) triangles
                              // indices(3 * triangles) count normals(3 * count) count
                              // places(2 * count)
    GRAPHICS_MODEL = 24,      // pose tint(4) file pick seconds (below 0: at rest) loops count
                              // bytes(count): its animation's name
    GRAPHICS_LABEL = 25,      // at(3) color(4) font size align line_height crisp pick count
                              // bytes(count)
    GRAPHICS_SHAPE = 26,      // pose material kind numbers(3) sides: see GRAPHICS_SHAPE_CYLINDER...
    GRAPHICS_TUBE = 27,       // pose material radius closed sides count points(3 * count)
    GRAPHICS_INSTANCES = 28,  // colored count length solid(length) places(count * 7, or 11 with
                              // a color each when colored is 1)
    GRAPHICS_LINE_3D = 29,    // color(4) width closed glow count points(3 * count)
    GRAPHICS_SUN = 30,        // direction(3) color(3) intensity
    GRAPHICS_LAMP = 31,       // at(3) color(3) intensity range
    GRAPHICS_GROUP = 32,      // pose: the solids until GROUP_END are placed in it
    GRAPHICS_GROUP_END = 33,
    GRAPHICS_SPRITE_3D = 34,  // at(3) tint(4) image width height turn smooth glow pick
    GRAPHICS_SPOT = 35,       // at(3) direction(3) color(3) intensity range cone fade: the cosines
                              // where its light ends and where it starts to fade
    GRAPHICS_QUIT = 100,
    GRAPHICS_TITLE = 101,     // count bytes(count)
    GRAPHICS_WINDOW = 102,    // count bytes(count) count bytes(count) width height count
                              // numbers(count): another window (id, title, size, draw
                              // list), drawn apart (see `Other windows`)
};

// Floats per vertex: the position in clip space (x y z w), the color (r g b
// a), the place in the atlas (u v), whether the atlas is used (0 or 1, or 2
// for a glyph: the atlas's alpha there is a distance to the glyph's edge),
// how it takes light (0: Blinn-Phong; 1: not at all, as all of 2D; 2:
// metalness and roughness; 4 more when it glows), the normal (x y z),
// specular (or metalness), the place in the world (x y z), shininess (or
// roughness).
#define GRAPHICS_VERTEX_FLOATS 20

// A 3D shape drawn more than once is kept on the GPU, its corners in its own
// space, and a frame says only where its copies are: the vertex shader does
// the rest. Floats per corner: the position, the normal, and the place on
// the image (0 to 1). Three make a triangle, counterclockwise seen from
// outside.
#define GRAPHICS_CORNER_FLOATS 8
// Floats per copy of a shape: three rows of the matrix that turns, scales and
// moves it to its place from the eye (as floats are finer near 0), how much
// it is stretched along x y z before that, how it uses the atlas (as a
// vertex does), its color, its image's place in the atlas (left top width
// height), then how it takes light, specular, shininess and an unused one.
#define GRAPHICS_COPY_FLOATS 28

// A scene's uniforms (`View` in the shaders): the eye (x y z, then 1 for a
// lit 3D scene, 0 for 2D), the ambient light from above (r g b, then the
// number of lights), then up to GRAPHICS_LIGHTS lights of 8 floats: a
// position or a direction (x y z, then 0 for a sun, 1 for a lamp, 3 plus the
// cosine where it starts to fade for a spot) and a color times its intensity
// (r g b, then a range, 0 for none), then what follows. Each block takes 768
// bytes, so that its offset meets every GPU's alignment of uniforms. The
// first light is the scene's main one, which casts the shadows.
#define GRAPHICS_LIGHTS 8
#define GRAPHICS_VIEW_FLOATS 192
// Where each part of a block starts, after the lights.
enum {
    GRAPHICS_VIEW_GROUND = 8 + 8 * GRAPHICS_LIGHTS,    // r g b, exposure (0: not filmic)
    GRAPHICS_VIEW_FOG = GRAPHICS_VIEW_GROUND + 4,      // r g b, far (0: none)
    GRAPHICS_VIEW_SHADE = GRAPHICS_VIEW_FOG + 4,       // the fog's near, 1 with shadows, how far
                                                       // a point is moved along its normal, the
                                                       // size of the shadow map's texels
    GRAPHICS_VIEW_SHADOW = GRAPHICS_VIEW_SHADE + 4,    // the light's view: a matrix by columns
    GRAPHICS_VIEW_CONES = GRAPHICS_VIEW_SHADOW + 16,   // each light's direction and the cosine
                                                       // of its cone (spots)
    GRAPHICS_VIEW_CAMERA = GRAPHICS_VIEW_CONES + 4 * GRAPHICS_LIGHTS,  // from a place, seen from
                                                       // the eye, to clip space: a matrix
    GRAPHICS_VIEW_END = GRAPHICS_VIEW_CAMERA + 16,
};
// What the shaders read of a block.
#define GRAPHICS_VIEW_BYTES (GRAPHICS_VIEW_END * sizeof(float))
// The shadow map's side, in texels.
#define GRAPHICS_SHADOW_MAP 2048

// The atlas: an RGBA texture of a few layers holding every image drawn, each
// layer this many pixels on each side. A layer is made when the images of a
// frame do not fit in those there are.
#define GRAPHICS_ATLAS 2048
#define GRAPHICS_ATLAS_LAYERS 8

// A flat parallelogram (an image, a letter, a rectangle, one with round
// corners, an ellipse, a border), which the vertex shader makes the two
// triangles of. Its first corner and its sides are in clip space.
typedef struct GraphicsQuad {
    float at[2], across[2], down[2];
    float textured;  // how it uses the atlas, as a vertex does, or GRAPHICS_ROUND
    float ring;      // of a round one: how thick its border is, 0 when it is filled
    float color[4];
    // Its corners in the atlas (left top right bottom); of a round one, half
    // its width and height, the radius of its corners (below 0 for an
    // ellipse), and how far around it the parallelogram goes, for its edge.
    float about[4];
} GraphicsQuad;

#define GRAPHICS_QUAD_FLOATS 16
_Static_assert(sizeof(GraphicsQuad) == GRAPHICS_QUAD_FLOATS * 4, "a quad is 16 floats");

// `textured` for a rectangle with round corners or an ellipse, whose pixels
// tell how far they are from its edge. Their place from its center is where
// an image's place would be; half its size and its radius where the normal
// is, then the thickness of its border.
#define GRAPHICS_ROUND 5.0

// The layer of the atlas an image is in goes with how it is used.
#define GRAPHICS_LAYER 16.0

// Fewer quads than this one after the other go with the frame's vertices:
// that costs less than a draw of their own.
#define GRAPHICS_FEW_QUADS 16

// Where what a segment draws is.
enum {
    GRAPHICS_FROM_VERTICES = 0,  // the frame's own vertices
    GRAPHICS_FROM_QUADS = 1,     // its quads: `copies` of them from `copy_first` on
    GRAPHICS_FROM_SHAPES = 2,    // copies of a shape the GPU keeps
    GRAPHICS_FROM_LOOSE = 3,     // copies of a shape of this frame alone
    GRAPHICS_FROM_SKINS = 4,     // copies of a model's part that follows its joints
};

typedef struct GraphicsSegment {
    uint32_t first;       // first vertex, or the first index of a shape's corners
    uint32_t count;       // vertices, or indices of the shape
    int32_t kind;         // how it is drawn: 0 for 2D, else a 3D scene's (GRAPHICS_SOLID...)
    int32_t clear_depth;  // starts a 3D scene: its depth starts empty
    int32_t view;         // its block of uniforms
    int32_t cut;          // only `box` of the surface is drawn on
    float box[4];         // left bottom right top, in clip space
    // The vertices that cast shadows in the scene this segment starts, drawn
    // from its light first, with the copies of the segments that cast.
    uint32_t shadow_first, shadow_count;
    int32_t shadows;      // the scene this segment starts has shadows
    uint32_t copies;      // how many copies of a shape it draws; 0 for the frame's own vertices
    uint32_t copy_first;  // the first of them among the frame's copies
    int32_t casts;        // its copies cast shadows; 2 for those out of view, which only do that
    int32_t source;       // GRAPHICS_FROM_...
    int32_t unused[3];
} GraphicsSegment;

// Ints a segment takes, as destrier.js reads them.
#define GRAPHICS_SEGMENT_INTS 20
_Static_assert(sizeof(GraphicsSegment) == GRAPHICS_SEGMENT_INTS * 4, "a segment is 20 ints");

// Floats for each joint of a frame's models.
#define GRAPHICS_JOINT_FLOATS 12

struct GraphicsKeptShape;

// A solid's vertices in the frame, or its place among the scene's copies of
// shapes, and when it is drawn among its scene's (`graphics_scene_done`).
typedef struct GraphicsItem {
    struct GraphicsKeptShape *shape;  // it is a copy of this shape; NULL for vertices
    uint32_t turn;  // what is drawn at any time goes in this order: a shape's copies together
    uint32_t first, count;
    int32_t order;
    int32_t kind;
    double distance;  // from the eye
    uint32_t index;
    uint64_t where;   // tells where a copy is, and of what shape
} GraphicsItem;

// The most corners a round clip's outline keeps (its 36, and room for
// the outer clip's cuts).
#define GRAPHICS_CLIP_POINTS 80

typedef struct GraphicsFrame {
    float clear[4];
    float *vertices;
    size_t vertex_count;
    size_t vertex_capacity;
    // Those of 2D, and the first one in no segment yet.
    GraphicsQuad *quads;
    size_t quad_count;
    size_t quad_capacity;
    size_t quad_waiting;
    // The 3D scene being encoded: its solids, and room to put their
    // vertices in order.
    GraphicsItem *items;
    size_t item_count;
    size_t item_capacity;
    float *ordered;
    size_t ordered_capacity;
    // GRAPHICS_COPY_FLOATS for each copy of a shape in the scene being
    // encoded, as its items come.
    float *placed;
    size_t placed_count;
    size_t placed_capacity;
    // The frame's, in the order they are drawn in.
    float *copies;
    size_t copy_count;
    size_t copy_capacity;
    // The shapes of this frame alone: GRAPHICS_CORNER_FLOATS for each corner,
    // and three indices of corners for each triangle.
    float *loose;
    size_t loose_count;
    size_t loose_capacity;
    uint32_t *loose_indices;
    size_t loose_index_count;
    size_t loose_index_capacity;
    // Where the joints of its models take what follows them:
    // GRAPHICS_JOINT_FLOATS each, three rows of a matrix.
    float *joints;
    size_t joint_count;
    size_t joint_capacity;
    // How many of its scenes have shadows, and what tells their shadow map
    // from another's: where the light is and what casts them.
    int32_t shadowed;
    uint64_t shadow_map;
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
    // The clips in force (left, bottom, right, top in clip space), each
    // inside the one before; only the innermost cuts. Deeper than the
    // array, the innermost kept stands for the rest.
    double clips[32][4];
    // A clip with round corners also cuts to its outline: a convex polygon
    // in clip space (`clip_counts` points; 0 for a plain rectangle).
    double clip_shapes[32][2 * GRAPHICS_CLIP_POINTS];
    int32_t clip_counts[32];
    int32_t clip_depth;
    // A 2D triangle's vertices waiting for the third, to be cut by the clip.
    double pending[3][20];
    int32_t pending_count;
} GraphicsFrame;

typedef struct GraphicsCamera {
    double view_projection[16];  // by columns
    double from_eye[16];         // the same, for places seen from the eye
    double side[3], upward[3];   // the eye's right and up, in the world
    double focal;                // how many logical pixels a metre takes, a metre away
} GraphicsCamera;

// An image packed into the atlas, known by its bytes (the same object, of
// the same length, with the same sampled bytes). A model's textures are
// Strings of their own, made when the model is read.
typedef struct GraphicsImage {
    const String *bytes;
    int64_t length;
    uint64_t sample;
    uint64_t swapped;             // a hash of the colors swapped in it; 0 for none
    int32_t x, y, width, height;  // in the atlas; width 0 when it cannot be read
    int32_t layer;                // of the atlas
    bool clear;                   // some of its pixels are see-through
    int32_t below;  // how far under it in the atlas its normal map is, as large; 0 for none
} GraphicsImage;

static struct {
    struct {
        unsigned char *pixels;                    // GRAPHICS_ATLAS squared, RGBA
        int32_t shelf_x, shelf_y, shelf_height;  // where the next image goes
        int32_t dirty_top, dirty_bottom;          // rows changed since the GPU's copy
    } layers[GRAPHICS_ATLAS_LAYERS];
    int32_t layer_count;
    GraphicsImage *images;
    size_t count;
    size_t capacity;
    int32_t generation;  // bumped when the atlas starts over
    uint32_t frame;      // counts the frames encoded
    uint32_t cleared;    // the one it last started over in, for want of room; 0 for none
} graphics_atlas;

// Device pixels for each logical pixel of what is drawn on, as far as known.
static double graphics_density = 1.0;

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
    frame->clip_depth = 0;
    frame->pending_count = 0;
    frame->item_count = 0;
    frame->copy_count = 0;
    frame->quad_count = 0;
    frame->quad_waiting = 0;
    frame->loose_count = 0;
    frame->loose_index_count = 0;
    frame->joint_count = 0;
    frame->shadowed = 0;
    frame->shadow_map = 0;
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

static void graphics_quads_done(GraphicsFrame *frame);

static void graphics_segment(GraphicsFrame *frame, int32_t kind, int clear_depth, int32_t view) {
    graphics_quads_done(frame);
    if (!clear_depth && frame->segment_count > 0) {
        GraphicsSegment *last = &frame->segments[frame->segment_count - 1];
        if (last->kind == kind && last->view == view && last->copies == 0) {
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
        .kind = kind,
        .clear_depth = clear_depth,
        .view = view,
        .cut = 0,
    };
}

// The 3D scene just begun keeps to `within` (left, top, width, height) of the
// surface's `width` by `height`, and to the clip around it.
static void graphics_cut_scene(GraphicsFrame *frame, const double within[4], double width,
                               double height) {
    double box[4] = {
        2.0 * within[0] / width - 1.0,
        1.0 - 2.0 * (within[1] + within[3]) / height,
        2.0 * (within[0] + within[2]) / width - 1.0,
        1.0 - 2.0 * within[1] / height,
    };
    if (frame->clip_depth > 0) {
        const double *outer = frame->clips[(frame->clip_depth < 32 ? frame->clip_depth : 32) - 1];
        box[0] = fmax(box[0], outer[0]);
        box[1] = fmax(box[1], outer[1]);
        box[2] = fmin(box[2], outer[2]);
        box[3] = fmin(box[3], outer[3]);
    }
    GraphicsSegment *segment = &frame->segments[frame->segment_count - 1];
    segment->cut = 1;
    for (int index = 0; index < 4; index++) {
        segment->box[index] = (float)fmin(fmax(box[index], -1.0), 1.0);
    }
}

// A segment's box in the pixels of a target of `width` by `height`: left, top,
// width and height. False when nothing of it is there.
static bool graphics_cut_pixels(const GraphicsSegment *segment, uint32_t width, uint32_t height,
                                uint32_t out[4]) {
    double left = round((segment->box[0] + 1.0) / 2.0 * width);
    double right = round((segment->box[2] + 1.0) / 2.0 * width);
    double top = round((1.0 - segment->box[3]) / 2.0 * height);
    double bottom = round((1.0 - segment->box[1]) / 2.0 * height);
    if (right <= left || bottom <= top) {
        return false;
    }
    out[0] = (uint32_t)left;
    out[1] = (uint32_t)top;
    out[2] = (uint32_t)(right - left);
    out[3] = (uint32_t)(bottom - top);
    return true;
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

static void graphics_vertex_out(GraphicsFrame *frame, const GraphicsVertex *vertex) {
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

_Static_assert(sizeof(GraphicsVertex) == 20 * sizeof(double), "a vertex is 20 doubles");

// The part of the polygon `in` (`count` vertices) on the inner side of one
// edge of the clip: `axis` 0 for x, 1 for y, keeping values at least `limit`
// (`sign` 1) or at most it (`sign` -1). Every value of a vertex is
// interpolated along a cut side: 2D vertices are flat (w is 1).
static int graphics_clip_edge(const GraphicsVertex *in, int count, GraphicsVertex *out, int axis,
                              double limit, double sign) {
    int made = 0;
    for (int index = 0; index < count; index++) {
        const GraphicsVertex *from = &in[index];
        const GraphicsVertex *to = &in[(index + 1) % count];
        double a = sign * (from->clip[axis] - limit);
        double b = sign * (to->clip[axis] - limit);
        if (a >= 0) {
            out[made++] = *from;
        }
        if ((a >= 0) != (b >= 0)) {
            double share = a / (a - b);
            const double *x = (const double *)from;
            const double *y = (const double *)to;
            double *z = (double *)&out[made++];
            for (int value = 0; value < 20; value++) {
                z[value] = x[value] + (y[value] - x[value]) * share;
            }
        }
    }
    return made;
}

// The line through side `side` of the convex polygon `shape` (counterclockwise
// in clip space, y up) as a b c, positive inside it: a x + b y + c.
static void graphics_side_level(const double *shape, int32_t count, int32_t side,
                                double level[3]) {
    const double *a = shape + 2 * side;
    const double *b = shape + 2 * ((side + 1) % count);
    level[0] = a[1] - b[1];
    level[1] = b[0] - a[0];
    level[2] = -(level[0] * a[0] + level[1] * a[1]);
}

static bool graphics_inside_shape(const double *shape, int32_t count, const double *point) {
    for (int32_t side = 0; side < count; side++) {
        double level[3];
        graphics_side_level(shape, count, side, level);
        if (level[0] * point[0] + level[1] * point[1] + level[2] < 0) {
            return false;
        }
    }
    return true;
}

// The part of the polygon `in` on the inner side of the line `level` (as
// graphics_side_level gives it), its values interpolated along cut sides.
static int graphics_clip_level(const GraphicsVertex *in, int count, GraphicsVertex *out,
                               const double level[3]) {
    int made = 0;
    for (int index = 0; index < count; index++) {
        const GraphicsVertex *from = &in[index];
        const GraphicsVertex *to = &in[(index + 1) % count];
        double a = level[0] * from->clip[0] + level[1] * from->clip[1] + level[2];
        double b = level[0] * to->clip[0] + level[1] * to->clip[1] + level[2];
        if (a >= 0) {
            out[made++] = *from;
        }
        if ((a >= 0) != (b >= 0)) {
            double share = a / (a - b);
            const double *x = (const double *)from;
            const double *y = (const double *)to;
            double *z = (double *)&out[made++];
            for (int value = 0; value < 20; value++) {
                z[value] = x[value] + (y[value] - x[value]) * share;
            }
        }
    }
    return made;
}

// A vertex of the frame. In a clip, outside 3D scenes, triangles are cut to
// the innermost clip: whole ones inside go as they are, those outside are
// left out, the rest are cut and fanned into triangles again.
static void graphics_vertex(GraphicsFrame *frame, const GraphicsVertex *vertex) {
    bool flat = frame->segment_count == 0 || frame->segments[frame->segment_count - 1].kind == 0;
    if (flat && frame->quad_waiting < frame->quad_count) {
        graphics_quads_done(frame);
    }
    if (frame->clip_depth == 0 || !flat) {
        graphics_vertex_out(frame, vertex);
        return;
    }
    memcpy(frame->pending[frame->pending_count++], vertex, sizeof *vertex);
    if (frame->pending_count < 3) {
        return;
    }
    frame->pending_count = 0;
    int depth = frame->clip_depth < 32 ? frame->clip_depth : 32;
    const double *box = frame->clips[depth - 1];
    GraphicsVertex first[3];
    memcpy(first, frame->pending, sizeof first);
    bool inside = true;
    for (int axis = 0; axis < 2; axis++) {
        int below = 0, above = 0;
        for (int corner = 0; corner < 3; corner++) {
            below += first[corner].clip[axis] < box[axis];
            above += first[corner].clip[axis] > box[axis + 2];
        }
        if (below == 3 || above == 3) {
            return;
        }
        inside = inside && below == 0 && above == 0;
    }
    int32_t sides = frame->clip_counts[depth - 1];
    const double *shape = frame->clip_shapes[depth - 1];
    if (inside && sides > 0) {
        for (int corner = 0; corner < 3 && inside; corner++) {
            inside = graphics_inside_shape(shape, sides, first[corner].clip);
        }
    }
    if (inside) {
        for (int corner = 0; corner < 3; corner++) {
            graphics_vertex_out(frame, &first[corner]);
        }
        return;
    }
    // Each edge adds at most one corner: 3 + 4, then one for each side of
    // a round clip's outline.
    GraphicsVertex one[8 + GRAPHICS_CLIP_POINTS], two[8 + GRAPHICS_CLIP_POINTS];
    int count = graphics_clip_edge(first, 3, one, 0, box[0], 1.0);
    count = graphics_clip_edge(one, count, two, 0, box[2], -1.0);
    count = graphics_clip_edge(two, count, one, 1, box[1], 1.0);
    count = graphics_clip_edge(one, count, two, 1, box[3], -1.0);
    for (int32_t side = 0; side < sides && count > 0; side++) {
        double level[3];
        graphics_side_level(shape, sides, side, level);
        count = graphics_clip_level(two, count, one, level);
        memcpy(two, one, (size_t)count * sizeof *one);
    }
    for (int corner = 1; corner + 1 < count; corner++) {
        graphics_vertex_out(frame, &two[0]);
        graphics_vertex_out(frame, &two[corner]);
        graphics_vertex_out(frame, &two[corner + 1]);
    }
}

// The vertices of `quad`: those of its two triangles, as the vertex shader
// makes them.
static void graphics_quad_vertices(const GraphicsQuad *quad, GraphicsVertex out[6]) {
    static const double corners[6][2] = {{0, 0}, {1, 0}, {1, 1}, {0, 0}, {1, 1}, {0, 1}};
    bool round = quad->textured == (float)GRAPHICS_ROUND;
    for (int index = 0; index < 6; index++) {
        double x = corners[index][0], y = corners[index][1];
        GraphicsVertex *vertex = &out[index];
        *vertex = (GraphicsVertex){
            .clip = {quad->at[0] + quad->across[0] * x + quad->down[0] * y,
                     quad->at[1] + quad->across[1] * x + quad->down[1] * y, 0.0, 1.0},
            .color = {quad->color[0], quad->color[1], quad->color[2], quad->color[3]},
            .u = quad->about[0] + (quad->about[2] - quad->about[0]) * x,
            .v = quad->about[1] + (quad->about[3] - quad->about[1]) * y,
            .textured = quad->textured,
            .emissive = 1.0,
        };
        if (round) {
            vertex->u = (2.0 * x - 1.0) * (quad->about[0] + quad->about[3]);
            vertex->v = (2.0 * y - 1.0) * (quad->about[1] + quad->about[3]);
            for (int axis = 0; axis < 3; axis++) {
                vertex->normal[axis] = quad->about[axis];
            }
            vertex->specular = quad->ring;
        }
    }
}

// The quads since the last segment get theirs, or, when they are few, become
// vertices.
static void graphics_quads_done(GraphicsFrame *frame) {
    size_t first = frame->quad_waiting, count = frame->quad_count - first;
    if (count == 0) {
        return;
    }
    frame->quad_waiting = frame->quad_count;
    GraphicsSegment *last = &frame->segments[frame->segment_count - 1];
    if (count < GRAPHICS_FEW_QUADS) {
        for (size_t index = first; index < first + count; index++) {
            GraphicsVertex corners[6];
            graphics_quad_vertices(&frame->quads[index], corners);
            for (int corner = 0; corner < 6; corner++) {
                graphics_vertex_out(frame, &corners[corner]);
            }
        }
        frame->quad_count = frame->quad_waiting = first;
        return;
    }
    // After the vertices there are; what comes next goes in a segment of
    // vertices again.
    int32_t view = last->view;
    if (frame->segment_count + 2 > frame->segment_capacity) {
        frame->segment_capacity = (frame->segment_count + 2) * 2;
        frame->segments = realloc(frame->segments, frame->segment_capacity * sizeof *frame->segments);
    }
    frame->segments[frame->segment_count++] = (GraphicsSegment){
        .count = 6,
        .kind = 0,
        .view = view,
        .copies = (uint32_t)count,
        .copy_first = (uint32_t)first,
        .source = GRAPHICS_FROM_QUADS,
    };
    frame->segments[frame->segment_count++] = (GraphicsSegment){
        .first = (uint32_t)frame->vertex_count, .kind = 0, .view = view};
}

// Adds a quad to the frame's 2D, unless none of it shows. One that a clip
// cuts goes as triangles.
static void graphics_quad(GraphicsFrame *frame, const GraphicsQuad *quad) {
    double low[2], high[2];
    for (int axis = 0; axis < 2; axis++) {
        double a = quad->at[axis], b = quad->across[axis], c = quad->down[axis];
        low[axis] = a + fmin(b, 0.0) + fmin(c, 0.0);
        high[axis] = a + fmax(b, 0.0) + fmax(c, 0.0);
        if (!(high[axis] >= -1.0 && low[axis] <= 1.0)) {
            return;
        }
    }
    if (frame->clip_depth > 0) {
        int depth = (frame->clip_depth < 32 ? frame->clip_depth : 32) - 1;
        const double *box = frame->clips[depth];
        bool inside = true;
        for (int axis = 0; axis < 2; axis++) {
            if (high[axis] < box[axis] || low[axis] > box[axis + 2]) {
                return;
            }
            inside = inside && low[axis] >= box[axis] && high[axis] <= box[axis + 2];
        }
        int32_t sides = frame->clip_counts[depth];
        for (int corner = 0; corner < 4 && inside && sides > 0; corner++) {
            double x = corner & 1, y = corner >> 1;
            double point[2] = {quad->at[0] + quad->across[0] * x + quad->down[0] * y,
                               quad->at[1] + quad->across[1] * x + quad->down[1] * y};
            inside = graphics_inside_shape(frame->clip_shapes[depth], sides, point);
        }
        if (!inside) {
            GraphicsVertex corners[6];
            graphics_quad_vertices(quad, corners);
            for (int corner = 0; corner < 6; corner++) {
                graphics_vertex(frame, &corners[corner]);
            }
            return;
        }
    }
    if (frame->quad_count == frame->quad_capacity) {
        frame->quad_capacity = frame->quad_capacity == 0 ? 256 : frame->quad_capacity * 2;
        frame->quads = realloc(frame->quads, frame->quad_capacity * sizeof *frame->quads);
    }
    frame->quads[frame->quad_count++] = *quad;
}

static double *graphics_rounded(const double *box, double radius, int64_t *count);

// Starts a clip: the rectangle `area` (x y width height, then the radius
// of its corners) through `transform`, as the box around it in clip space,
// cut to the clip it is in. With round corners it also cuts to its outline
// (turned and scaled as drawn), and to the outline of a round clip it is
// in.
static void graphics_clip_push(GraphicsFrame *frame, const double *transform, const double *area,
                               double width, double height) {
    double box[4] = {1e300, 1e300, -1e300, -1e300};
    for (int corner = 0; corner < 4; corner++) {
        double x = area[0] + (corner & 1 ? area[2] : 0.0);
        double y = area[1] + (corner & 2 ? area[3] : 0.0);
        double cx = (transform[0] * x + transform[2] * y + transform[4]) / width * 2.0 - 1.0;
        double cy = 1.0 - (transform[1] * x + transform[3] * y + transform[5]) / height * 2.0;
        box[0] = fmin(box[0], cx);
        box[1] = fmin(box[1], cy);
        box[2] = fmax(box[2], cx);
        box[3] = fmax(box[3], cy);
    }
    int32_t outer_count = 0;
    const double *outer_shape = NULL;
    if (frame->clip_depth > 0) {
        int outer_depth = (frame->clip_depth < 32 ? frame->clip_depth : 32) - 1;
        const double *outer = frame->clips[outer_depth];
        box[0] = fmax(box[0], outer[0]);
        box[1] = fmax(box[1], outer[1]);
        box[2] = fmin(box[2], outer[2]);
        box[3] = fmin(box[3], outer[3]);
        outer_count = frame->clip_counts[outer_depth];
        outer_shape = frame->clip_shapes[outer_depth];
    }
    // The outline: this clip's own when its corners are round, else the
    // outer one's (inside the box, so cutting to both is cutting to it).
    double shape[2 * GRAPHICS_CLIP_POINTS];
    int32_t count = 0;
    if (area[4] > 0.0) {
        int64_t total = 0;
        double *points = graphics_rounded(area, area[4], &total);
        // Clip space has y up: the outline, clockwise as drawn (y down),
        // is read backwards.
        for (int64_t index = total - 1; index >= 0 && count < GRAPHICS_CLIP_POINTS / 2; index--) {
            double x = points[2 * index], y = points[2 * index + 1];
            double px = transform[0] * x + transform[2] * y + transform[4];
            double py = transform[1] * x + transform[3] * y + transform[5];
            shape[2 * count] = px / width * 2.0 - 1.0;
            shape[2 * count + 1] = 1.0 - py / height * 2.0;
            count++;
        }
        free(points);
        // A mirroring transform turns it back: keep it counterclockwise.
        double area_sum = 0;
        for (int32_t index = 0; index < count; index++) {
            int32_t next = (index + 1) % count;
            area_sum += shape[2 * index] * shape[2 * next + 1] - shape[2 * next] * shape[2 * index + 1];
        }
        if (area_sum < 0) {
            for (int32_t low = 0, high = count - 1; low < high; low++, high--) {
                double swap_x = shape[2 * low], swap_y = shape[2 * low + 1];
                shape[2 * low] = shape[2 * high];
                shape[2 * low + 1] = shape[2 * high + 1];
                shape[2 * high] = swap_x;
                shape[2 * high + 1] = swap_y;
            }
        }
        // Cut to the outer outline: convex cut by convex.
        double cut[2 * GRAPHICS_CLIP_POINTS];
        for (int32_t side = 0; side < outer_count && count > 0; side++) {
            double level[3];
            graphics_side_level(outer_shape, outer_count, side, level);
            int32_t made = 0;
            for (int32_t index = 0; index < count && made + 2 <= GRAPHICS_CLIP_POINTS; index++) {
                const double *a = shape + 2 * index;
                const double *b = shape + 2 * ((index + 1) % count);
                double at_a = level[0] * a[0] + level[1] * a[1] + level[2];
                double at_b = level[0] * b[0] + level[1] * b[1] + level[2];
                if (at_a >= 0) {
                    cut[2 * made] = a[0];
                    cut[2 * made + 1] = a[1];
                    made++;
                }
                if ((at_a >= 0) != (at_b >= 0)) {
                    double share = at_a / (at_a - at_b);
                    cut[2 * made] = a[0] + (b[0] - a[0]) * share;
                    cut[2 * made + 1] = a[1] + (b[1] - a[1]) * share;
                    made++;
                }
            }
            memcpy(shape, cut, (size_t)made * 2 * sizeof *cut);
            count = made;
        }
        if (count < 3) {
            // Nothing left: an empty box cuts everything.
            box[2] = box[0] - 1.0;
            count = 0;
        }
    } else if (outer_count > 0) {
        memcpy(shape, outer_shape, (size_t)outer_count * 2 * sizeof *shape);
        count = outer_count;
    }
    if (frame->clip_depth < 32) {
        memcpy(frame->clips[frame->clip_depth], box, sizeof box);
        memcpy(frame->clip_shapes[frame->clip_depth], shape, (size_t)count * 2 * sizeof *shape);
        frame->clip_counts[frame->clip_depth] = count;
    }
    frame->clip_depth++;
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
    for (int32_t layer = 0; layer < graphics_atlas.layer_count; layer++) {
        graphics_atlas.layers[layer].shelf_x = 0;
        graphics_atlas.layers[layer].shelf_y = 0;
        graphics_atlas.layers[layer].shelf_height = 0;
    }
    graphics_atlas.generation++;
}

// How many rows of `layer` hold images.
static int32_t graphics_atlas_rows(int32_t layer) {
    return graphics_atlas.layers[layer].shelf_y + graphics_atlas.layers[layer].shelf_height;
}

// Room for `width` by `height` pixels on the shelves of `layer`, from its
// top.
static bool graphics_atlas_shelf(int32_t layer, int32_t width, int32_t height, int32_t *x,
                                 int32_t *y) {
    int32_t left = graphics_atlas.layers[layer].shelf_x;
    int32_t top = graphics_atlas.layers[layer].shelf_y;
    int32_t tall = graphics_atlas.layers[layer].shelf_height;
    if (left + width > GRAPHICS_ATLAS) {
        top += tall;
        left = 0;
        tall = 0;
    }
    if (top + height > GRAPHICS_ATLAS) {
        return false;
    }
    *x = left;
    *y = top;
    graphics_atlas.layers[layer].shelf_x = left + width;
    graphics_atlas.layers[layer].shelf_y = top;
    graphics_atlas.layers[layer].shelf_height = height > tall ? height : tall;
    return true;
}

// The atlas is told to start over at most once in this many frames: when it
// is full again sooner, what is drawn now does not fit, and it gets another
// layer.
#define GRAPHICS_ATLAS_FRAMES 16

// Room for an image of `width` by `height` (and a pixel around it, so that
// smoothing never reads a neighbour). When there is none, the atlas starts
// over (what the frame draws is placed again as it comes: see
// `graphics_encode`) or gets another layer. False for one bigger than a
// layer.
static bool graphics_atlas_place(int32_t width, int32_t height, int32_t *x, int32_t *y,
                                 int32_t *layer) {
    int32_t across = width + 2, down = height + 2;
    if (across > GRAPHICS_ATLAS || down > GRAPHICS_ATLAS) {
        return false;
    }
    int32_t found = 0;
    while (found < graphics_atlas.layer_count &&
           !graphics_atlas_shelf(found, across, down, x, y)) {
        found++;
    }
    if (found == graphics_atlas.layer_count) {
        bool again = graphics_atlas.cleared != 0 &&
                     graphics_atlas.frame - graphics_atlas.cleared < GRAPHICS_ATLAS_FRAMES;
        if (found == 0 || (again && found < GRAPHICS_ATLAS_LAYERS)) {
            graphics_atlas.layers[found].pixels =
                calloc((size_t)GRAPHICS_ATLAS * GRAPHICS_ATLAS, 4);
            graphics_atlas.layers[found].dirty_top = GRAPHICS_ATLAS;
            graphics_atlas.layer_count++;
        } else {
            graphics_atlas_clear();
            graphics_atlas.cleared = graphics_atlas.frame;
            found = 0;
        }
        graphics_atlas_shelf(found, across, down, x, y);
    }
    *x += 1;
    *y += 1;
    *layer = found;
    return true;
}

// Copies decoded pixels into the atlas at (x, y) of `layer`, repeating the
// edges into the pixel around them.
static void graphics_atlas_copy(const unsigned char *pixels, int32_t width, int32_t height,
                                int32_t x, int32_t y, int32_t layer) {
    unsigned char *atlas = graphics_atlas.layers[layer].pixels;
    for (int32_t row = -1; row <= height; row++) {
        int32_t from_row = row < 0 ? 0 : row >= height ? height - 1 : row;
        const unsigned char *from = pixels + (size_t)from_row * width * 4;
        unsigned char *to = atlas + ((size_t)(y + row) * GRAPHICS_ATLAS + x) * 4;
        memcpy(to - 4, from, 4);
        memcpy(to, from, (size_t)width * 4);
        memcpy(to + (size_t)width * 4, from + ((size_t)width - 1) * 4, 4);
    }
    if (y - 1 < graphics_atlas.layers[layer].dirty_top) {
        graphics_atlas.layers[layer].dirty_top = y - 1;
    }
    if (y + height + 1 > graphics_atlas.layers[layer].dirty_bottom) {
        graphics_atlas.layers[layer].dirty_bottom = y + height + 1;
    }
}

#ifndef DESTRIER_WEB
static const GraphicsImage *graphics_media_image(const char *id, size_t length);
#endif

// A color of a swap (0.0 to 1.0) as a byte.
static unsigned char graphics_byte(double value) {
    return (unsigned char)lround((value < 0.0 ? 0.0 : value > 1.0 ? 1.0 : value) * 255.0);
}

// A hash of `count` color swaps (8 numbers each: from, then to), never 0;
// 0 for none.
static uint64_t graphics_swaps_hash(const double *swaps, int64_t count) {
    if (count <= 0) {
        return 0;
    }
    uint64_t hash = 1469598103934665603ull;
    for (int64_t index = 0; index < count * 8; index++) {
        hash = (hash ^ graphics_byte(swaps[index])) * 1099511628211ull;
    }
    return hash == 0 ? 1 : hash;
}

// The image `bytes` in the atlas, decoded and packed the first time, with
// `count` color swaps (8 numbers each: a color, then the color its pixels
// become; a copy of its own per list of swaps). Bytes of "\0media:" and a
// player's id stand for that player's picture.
static const GraphicsImage *graphics_atlas_image_swapped(const String *bytes, const double *swaps,
                                                         int64_t swap_count) {
    static const GraphicsImage nothing = {0};
    if (bytes->length >= 7 && memcmp(bytes->bytes, "\0media:", 7) == 0) {
#ifndef DESTRIER_WEB
        const GraphicsImage *picture =
            graphics_media_image(bytes->bytes + 7, (size_t)(bytes->length - 7));
        return picture != NULL ? picture : &nothing;
#else
        return &nothing;
#endif
    }
    uint64_t sample = graphics_sample(bytes);
    uint64_t swapped = graphics_swaps_hash(swaps, swap_count);
    for (size_t index = 0; index < graphics_atlas.count; index++) {
        GraphicsImage *image = &graphics_atlas.images[index];
        if (image->length == bytes->length && image->sample == sample &&
            image->swapped == swapped &&
            (image->bytes == bytes ||
             memcmp(image->bytes->bytes, bytes->bytes, (size_t)bytes->length) == 0)) {
            return image;
        }
    }
    int width = 0, height = 0, channels = 0;
    unsigned char *pixels = NULL;
    if (bytes->length > 0 && bytes->length < INT32_MAX) {
        pixels = stbi_load_from_memory((const unsigned char *)bytes->bytes, (int)bytes->length,
                                       &width, &height, &channels, 4);
    }
    if (pixels != NULL && swap_count > 0) {
        for (int64_t at = 0; at < (int64_t)width * height; at++) {
            unsigned char *pixel = pixels + at * 4;
            for (int64_t index = 0; index < swap_count; index++) {
                const double *swap = swaps + index * 8;
                if (pixel[0] == graphics_byte(swap[0]) && pixel[1] == graphics_byte(swap[1]) &&
                    pixel[2] == graphics_byte(swap[2]) && pixel[3] == graphics_byte(swap[3])) {
                    for (int channel = 0; channel < 4; channel++) {
                        pixel[channel] = graphics_byte(swap[4 + channel]);
                    }
                    break;
                }
            }
        }
    }
    int32_t x = 0, y = 0, layer = 0;
    bool placed = pixels != NULL && graphics_atlas_place(width, height, &x, &y, &layer);
    bool clear = false;
    for (size_t at = 3; placed && !clear && at < (size_t)width * height * 4; at += 4) {
        clear = pixels[at] < 255;
    }
    if (placed) {
        graphics_atlas_copy(pixels, width, height, x, y, layer);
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
        .swapped = swapped,
        .x = x,
        .y = y,
        .width = placed ? width : 0,
        .height = placed ? height : 0,
        .layer = layer,
        .clear = clear,
    };
    return image;
}

static const GraphicsImage *graphics_atlas_image(const String *bytes) {
    return graphics_atlas_image_swapped(bytes, NULL, 0);
}

// `bytes`' image (white without one) in the atlas with the normal map
// `bumps` under it, both as large as the larger, the map's slopes times
// `scale`.
static const GraphicsImage *graphics_atlas_bumped(const String *bytes, const String *bumps,
                                                  double scale) {
    static const GraphicsImage nothing = {0};
    uint64_t sample = graphics_sample(bumps);
    // What is over it tells it apart from the map on its own.
    double about[2] = {scale, bytes != NULL ? (double)bytes->length : -1.0};
    uint64_t over = 0x9e3779b97f4a7c15u;
    for (int index = 0; index < 2; index++) {
        uint64_t bits;
        memcpy(&bits, &about[index], sizeof bits);
        over = (over ^ bits) * 1099511628211u;
    }
    over = (over ^ (bytes != NULL ? graphics_sample(bytes) : 0)) * 1099511628211u;
    for (size_t index = 0; index < graphics_atlas.count; index++) {
        const GraphicsImage *image = &graphics_atlas.images[index];
        if (image->length == bumps->length && image->sample == sample && image->swapped == over &&
            (image->bytes == bumps ||
             memcmp(image->bytes->bytes, bumps->bytes, (size_t)bumps->length) == 0)) {
            return image;
        }
    }
    int size[2][2] = {{0, 0}, {0, 0}}, channels = 0;
    unsigned char *from[2] = {NULL, NULL};
    if (bytes != NULL && bytes->length < INT32_MAX) {
        from[0] = stbi_load_from_memory((const unsigned char *)bytes->bytes, (int)bytes->length,
                                        &size[0][0], &size[0][1], &channels, 4);
    }
    if (bumps->length < INT32_MAX) {
        from[1] = stbi_load_from_memory((const unsigned char *)bumps->bytes, (int)bumps->length,
                                        &size[1][0], &size[1][1], &channels, 4);
    }
    if (from[1] == NULL || (bytes != NULL && from[0] == NULL)) {
        fprintf(stderr, "graphics: an image is not a PNG or JPEG file it can read\n");
        stbi_image_free(from[0]);
        stbi_image_free(from[1]);
        return &nothing;
    }
    int32_t width = size[0][0] > size[1][0] ? size[0][0] : size[1][0];
    int32_t height = size[0][1] > size[1][1] ? size[0][1] : size[1][1];
    // Both fit in half the atlas.
    while (width > GRAPHICS_ATLAS / 2 || height * 2 + 2 > GRAPHICS_ATLAS / 2) {
        width = (width + 1) / 2;
        height = (height + 1) / 2;
    }
    // Two rows between them, the edge of each again, for smoothing.
    int32_t below = height + 2, rows = 2 * height + 2;
    unsigned char *pixels = malloc((size_t)width * rows * 4);
    bool clear = false;
    for (int32_t row = 0; row < rows; row++) {
        int which = row > height ? 1 : 0;
        int32_t own = which == 0 ? (row < height ? row : height - 1) : (row < below ? 0 : row - below);
        for (int32_t column = 0; column < width; column++) {
            unsigned char *out = pixels + ((size_t)row * width + column) * 4;
            if (from[which] == NULL) {
                memset(out, 255, 4);
                continue;
            }
            // The mean of the pixels it covers.
            int64_t left = (int64_t)column * size[which][0] / width;
            int64_t right = ((int64_t)column + 1) * size[which][0] / width;
            int64_t top = (int64_t)own * size[which][1] / height;
            int64_t bottom = ((int64_t)own + 1) * size[which][1] / height;
            int64_t sum[4] = {0, 0, 0, 0}, count = 0;
            for (int64_t y = top; y < (bottom > top ? bottom : top + 1); y++) {
                for (int64_t x = left; x < (right > left ? right : left + 1); x++, count++) {
                    for (int channel = 0; channel < 4; channel++) {
                        sum[channel] += from[which][(y * size[which][0] + x) * 4 + channel];
                    }
                }
            }
            for (int channel = 0; channel < 4; channel++) {
                double value = (double)sum[channel] / (double)count;
                if (which == 1 && channel < 2) {
                    value = fmin(fmax((value - 127.5) * scale + 127.5, 0), 255);
                }
                out[channel] = (unsigned char)(value + 0.5);
            }
            clear = clear || (which == 0 && out[3] < 255);
        }
    }
    stbi_image_free(from[0]);
    stbi_image_free(from[1]);
    int32_t x = 0, y = 0, layer = 0;
    if (!graphics_atlas_place(width, rows, &x, &y, &layer)) {
        free(pixels);
        return &nothing;
    }
    graphics_atlas_copy(pixels, width, rows, x, y, layer);
    free(pixels);
    if (graphics_atlas.count == graphics_atlas.capacity) {
        graphics_atlas.capacity = graphics_atlas.capacity == 0 ? 16 : graphics_atlas.capacity * 2;
        graphics_atlas.images = realloc(graphics_atlas.images,
                                        graphics_atlas.capacity * sizeof *graphics_atlas.images);
    }
    destrier_retain((void *)bumps);
    GraphicsImage *image = &graphics_atlas.images[graphics_atlas.count++];
    *image = (GraphicsImage){
        .bytes = bumps,
        .length = bumps->length,
        .sample = sample,
        .swapped = over,
        .x = x,
        .y = y,
        .width = width,
        .height = height,
        .layer = layer,
        .clear = clear,
        .below = below,
    };
    return image;
}

// The frame's image at `index` (a number of the draw list), with `count`
// color swaps, or NULL.
static const GraphicsImage *graphics_frame_image_swapped(double index, const double *swaps,
                                                         int64_t count) {
    if (graphics_no_images || graphics_images_list == NULL || index < 0 ||
        index >= (double)graphics_images_list->length) {
        return NULL;
    }
    String **items = (String **)graphics_images_list->data;
    const GraphicsImage *image = graphics_atlas_image_swapped(items[(int64_t)index], swaps, count);
    return image->width > 0 ? image : NULL;
}

static const GraphicsImage *graphics_frame_image(double index) {
    return graphics_frame_image_swapped(index, NULL, 0);
}

// A material's image: its number, and, a million for each, one more than
// that of its normal map.
#define GRAPHICS_BUMPS 1000000.0

static const GraphicsImage *graphics_material_image(double number) {
    if (number < GRAPHICS_BUMPS - 1.0 || graphics_no_images || graphics_images_list == NULL) {
        return graphics_frame_image(number);
    }
    double bumps = floor((number + 1.0) / GRAPHICS_BUMPS) - 1.0;
    double image = number - (bumps + 1.0) * GRAPHICS_BUMPS;
    double count = (double)graphics_images_list->length;
    if (bumps >= count || image >= count) {
        return NULL;
    }
    String **items = (String **)graphics_images_list->data;
    const GraphicsImage *both = graphics_atlas_bumped(
        image >= 0 ? items[(int64_t)image] : NULL, items[(int64_t)bumps], 1.0);
    return both->width > 0 ? both : NULL;
}

// ----- 2D --------------------------------------------------------------------------

// Room for `count` more vertices in the last segment, counted in; the first.
static float *graphics_vertices_for(GraphicsFrame *frame, size_t count) {
    if (frame->vertex_count + count > frame->vertex_capacity) {
        size_t capacity = frame->vertex_capacity == 0 ? 1024 : frame->vertex_capacity;
        while (capacity < frame->vertex_count + count) {
            capacity *= 2;
        }
        frame->vertex_capacity = capacity;
        frame->vertices =
            realloc(frame->vertices, capacity * GRAPHICS_VERTEX_FLOATS * sizeof(float));
    }
    if (frame->picking) {
        if (frame->vertex_count + count > frame->pick_capacity) {
            frame->pick_capacity = frame->vertex_capacity;
            frame->picks = realloc(frame->picks, frame->pick_capacity * sizeof *frame->picks);
        }
        for (size_t index = 0; index < count; index++) {
            frame->picks[frame->vertex_count + index] = frame->pick;
        }
    }
    float *out = frame->vertices + frame->vertex_count * GRAPHICS_VERTEX_FLOATS;
    frame->vertex_count += count;
    frame->segments[frame->segment_count - 1].count += (uint32_t)count;
    return out;
}

// The app draws on a canvas of fixed size (pixel art).
static bool graphics_canvas_on(void);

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
    if (frame->clip_depth == 0 && frame->quad_waiting == frame->quad_count) {
        // Nothing cuts it: straight to the frame's vertices.
        const double *corners[3] = {a, b, c};
        float *out = graphics_vertices_for(frame, 3);
        memset(out, 0, 3 * GRAPHICS_VERTEX_FLOATS * sizeof *out);
        for (int corner = 0; corner < 3; corner++, out += GRAPHICS_VERTEX_FLOATS) {
            double x = corners[corner][0], y = corners[corner][1];
            out[0] = (float)((transform[0] * x + transform[2] * y + transform[4]) / width * 2.0 -
                             1.0);
            out[1] = (float)(1.0 - (transform[1] * x + transform[3] * y + transform[5]) / height *
                                       2.0);
            out[3] = 1.0f;
            for (int channel = 0; channel < 4; channel++) {
                out[4 + channel] = (float)color[channel];
            }
            out[11] = 1.0f;
        }
        return;
    }
    graphics_point_2d(frame, transform, a[0], a[1], color, width, height, 0, 0, 0);
    graphics_point_2d(frame, transform, b[0], b[1], color, width, height, 0, 0, 0);
    graphics_point_2d(frame, transform, c[0], c[1], color, width, height, 0, 0, 0);
}

// The box x y w h of a 2D item, through its transform, `leaning` to the right
// (its top moved by this much of its height): `about`, `textured` and `ring`
// as in a GraphicsQuad.
static void graphics_box_2d(GraphicsFrame *frame, const double *transform, const double box[4],
                            double leaning, const double color[4], double textured,
                            const double about[4], double ring, double width, double height) {
    double sx = 2.0 / width, sy = -2.0 / height;
    double x = box[0] + leaning * box[3], y = box[1], lean = -leaning * box[3];
    GraphicsQuad quad = {
        .at = {(float)((transform[0] * x + transform[2] * y + transform[4]) * sx - 1.0),
               (float)((transform[1] * x + transform[3] * y + transform[5]) * sy + 1.0)},
        .across = {(float)(transform[0] * box[2] * sx), (float)(transform[1] * box[2] * sy)},
        .down = {(float)((transform[0] * lean + transform[2] * box[3]) * sx),
                 (float)((transform[1] * lean + transform[3] * box[3]) * sy)},
        .textured = (float)textured,
        .ring = (float)ring,
        .color = {(float)color[0], (float)color[1], (float)color[2], (float)color[3]},
        .about = {(float)about[0], (float)about[1], (float)about[2], (float)about[3]},
    };
    graphics_quad(frame, &quad);
}

// How many times larger a 2D item's transform draws it, or 0 when it does
// not turn and scale every way alike.
static double graphics_even_scale(const double *transform) {
    double a = transform[0], b = transform[1], c = transform[2], d = transform[3];
    double across = sqrt(a * a + b * b), down = sqrt(c * c + d * d);
    if (across <= 0.0 || fabs(across - down) > 0.01 * across ||
        fabs(a * c + b * d) > 0.01 * across * down) {
        return 0.0;
    }
    return across;
}

// The rectangle `box` with corners of `radius` (below 0 for the ellipse in
// it), filled or, with a `ring`, its border: its pixels tell how far they are
// from its edge. False when it must be cut into triangles: in pixel art,
// whose edges are not smoothed, and under a transform that is not even.
static bool graphics_round(GraphicsFrame *frame, const double *transform, const double box[4],
                           double radius, const double color[4], double ring, double width,
                           double height) {
    double scale = graphics_even_scale(transform);
    if (graphics_canvas_on() || scale == 0.0 || !(box[2] > 0.0) || !(box[3] > 0.0)) {
        return false;
    }
    double least = fmin(box[2], box[3]) / 2.0;
    if (radius < 0.0 && box[2] != box[3]) {
        // How far a place is from an ellipse is not exact away from it.
        if (least * scale < 2.0 || ring > 0.15 * least) {
            return false;
        }
    } else {
        radius = radius < 0.0 ? least : fmin(radius, least);
    }
    if (color[3] <= 0.0) {
        return true;
    }
    double around = ring / 2.0 + 1.0 / scale;
    const double outer[4] = {box[0] - around, box[1] - around, box[2] + 2.0 * around,
                             box[3] + 2.0 * around};
    const double about[4] = {box[2] / 2.0, box[3] / 2.0, radius, around};
    graphics_box_2d(frame, transform, outer, 0.0, color, GRAPHICS_ROUND, about, ring, width,
                    height);
    return true;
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
    // A convex one, as most are, is a fan: its corners all turn the same way,
    // and going around it goes left once and right once.
    bool convex = true;
    int changes = 0;
    double way = 0.0, first_way = 0.0;
    for (int64_t index = 0; index < count && convex; index++) {
        const double *a = points + 2 * index, *b = points + 2 * ((index + 1) % count);
        const double *c = points + 2 * ((index + 2) % count);
        convex = sign * graphics_turn(a, b, c) >= 0;
        double across = b[0] - a[0];
        if (across != 0.0) {
            changes += way != 0.0 && (across > 0.0) != (way > 0.0);
            first_way = first_way == 0.0 ? across : first_way;
            way = across;
        }
    }
    changes += way != 0.0 && (first_way > 0.0) != (way > 0.0);
    if (convex && changes <= 2) {
        for (int64_t index = 1; index + 1 < count; index++) {
            graphics_triangle_2d(frame, transform, points, points + 2 * index,
                                 points + 2 * (index + 1), color, width, height);
        }
        return;
    }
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

// A piece of a disc of `radius` at (x, y): from the way `from` (a unit
// vector), `turn` radians around it.
static void graphics_wedge(GraphicsFrame *frame, const double *transform, double x, double y,
                           double radius, const double from[2], double turn,
                           const double color[4], double width, double height) {
    // Sides short enough to look round: at most a quarter of a pixel inside.
    double scale = sqrt(fabs(transform[0] * transform[3] - transform[1] * transform[2]));
    double pixels = fmax(radius * scale, 0.5);
    double step = pixels > 0.5 ? 2.0 * acos(1.0 - 0.25 / pixels) : 1.6;
    int sides = (int)ceil(fabs(turn) / fmin(step, 0.8));
    sides = sides < 1 ? 1 : sides > 128 ? 128 : sides;
    const double center[2] = {x, y};
    double before[2] = {x + radius * from[0], y + radius * from[1]};
    for (int side = 1; side <= sides; side++) {
        double angle = turn * side / sides, across = cos(angle), up = sin(angle);
        double now[2] = {x + radius * (from[0] * across - from[1] * up),
                         y + radius * (from[0] * up + from[1] * across)};
        graphics_triangle_2d(frame, transform, center, before, now, color, width, height);
        memcpy(before, now, sizeof before);
    }
}

// A disc of `radius` at (x, y): a dot of a dashed line.
static void graphics_dot(GraphicsFrame *frame, const double *transform, double x, double y,
                         double radius, const double color[4], double width, double height) {
    static const double right[2] = {1.0, 0.0};
    graphics_wedge(frame, transform, x, y, radius, right, 2.0 * 3.14159265358979323846, color,
                   width, height);
}

// A line `thickness` wide through `points`, back to the first when `closed`,
// with round joins, and round ends when it is `rounded` (an open one). Where
// it turns little, as along a curve, the sides of its two parts meet; where
// it turns more, a wedge fills the outside of the turn.
static void graphics_polyline(GraphicsFrame *frame, const double *transform, const double *points,
                              int64_t count, bool closed, bool rounded, double thickness,
                              const double color[4], double width, double height) {
    if (count < 2 || thickness <= 0.0 || color[3] <= 0.0) {
        return;
    }
    double half = thickness / 2.0;
    // Each part's start, its way (a unit vector) and its length, without
    // those of no length.
    typedef struct {
        double at[2], way[2], length;
        double left[2], right[2];  // its two corners where it starts
    } Part;
    Part few[64];
    Part *parts = count + 1 > 64 ? malloc((size_t)(count + 1) * sizeof *parts) : few;
    int64_t made = 0, sides = closed ? count : count - 1;
    for (int64_t index = 0; index < sides; index++) {
        const double *a = points + 2 * index, *b = points + 2 * ((index + 1) % count);
        double across = b[0] - a[0], down = b[1] - a[1];
        double length = sqrt(across * across + down * down);
        if (length > 0.0) {
            parts[made++] = (Part){
                .at = {a[0], a[1]}, .way = {across / length, down / length}, .length = length};
        }
    }
    if (made == 0) {
        if (rounded || closed) {
            graphics_dot(frame, transform, points[0], points[1], half, color, width, height);
        }
        goto done;
    }
    const double *last = closed ? points : points + 2 * (count - 1);
    // The corners where each part ends: those the next starts with, or its
    // own when they do not meet.
    double ended[2][2] = {{0, 0}, {0, 0}};
    double first_ended[2][2] = {{0, 0}, {0, 0}};
    for (int64_t index = 0; index <= made; index++) {
        // The turn at the start of part `index` (at the end of the last one,
        // for `made`).
        Part *part = index < made ? &parts[index] : NULL;
        if (index == made && closed) {
            // Back at the first part's start, which knows how the last ends.
            memcpy(ended, first_ended, sizeof ended);
        } else {
            const Part *before = index > 0 ? &parts[index - 1] : closed ? &parts[made - 1] : NULL;
            const double *at = part != NULL ? part->at : last;
            const double *way = part != NULL ? part->way : before->way;
            bool meets = false;
            double turn = 0.0;
            if (before != NULL && part != NULL) {
                double along = before->way[0] * way[0] + before->way[1] * way[1];
                double cross = before->way[0] * way[1] - before->way[1] * way[0];
                // tan(turn / 2): how much further the outside of the turn
                // reaches, times half the thickness.
                double reach = along > -0.999 ? fabs(cross) / (1.0 + along) * half : 1e300;
                meets = along > 0.85 && reach < 0.5 * fmin(before->length, part->length);
                turn = atan2(cross, along);
                if (meets) {
                    double share = half / (1.0 + along);
                    double x = -(before->way[1] + way[1]) * share;
                    double y = (before->way[0] + way[0]) * share;
                    part->left[0] = ended[0][0] = at[0] + x;
                    part->left[1] = ended[0][1] = at[1] + y;
                    part->right[0] = ended[1][0] = at[0] - x;
                    part->right[1] = ended[1][1] = at[1] - y;
                }
            }
            if (!meets) {
                if (before != NULL) {
                    ended[0][0] = at[0] - before->way[1] * half;
                    ended[0][1] = at[1] + before->way[0] * half;
                    ended[1][0] = at[0] + before->way[1] * half;
                    ended[1][1] = at[1] - before->way[0] * half;
                }
                if (part != NULL) {
                    part->left[0] = at[0] - way[1] * half;
                    part->left[1] = at[1] + way[0] * half;
                    part->right[0] = at[0] + way[1] * half;
                    part->right[1] = at[1] - way[0] * half;
                }
                if (before != NULL && part != NULL) {
                    // The outside is on the left when it turns right.
                    double side = turn > 0.0 ? 1.0 : -1.0;
                    const double from[2] = {side * before->way[1], -side * before->way[0]};
                    graphics_wedge(frame, transform, at[0], at[1], half, from, turn, color, width,
                                   height);
                } else if (rounded) {
                    // An end: half a disc behind a start, or ahead of an end.
                    double side = part != NULL ? 1.0 : -1.0;
                    const double from[2] = {-side * way[1], side * way[0]};
                    graphics_wedge(frame, transform, at[0], at[1], half, from,
                                   3.14159265358979323846, color, width, height);
                }
            }
            if (index == 0) {
                memcpy(first_ended, ended, sizeof ended);
            }
        }
        if (index > 0) {
            const Part *drawn = &parts[index - 1];
            graphics_triangle_2d(frame, transform, drawn->left, ended[0], ended[1], color, width,
                                 height);
            graphics_triangle_2d(frame, transform, drawn->left, ended[1], drawn->right, color,
                                 width, height);
        }
    }
done:
    if (parts != few) {
        free(parts);
    }
}

// `graphics_polyline` cut into dashes: `dashes` (`dash_count` of them) are
// lengths along the line, on and off in turn, repeated (an odd count goes
// round twice, as in SVG). Each dash has round ends, so a dash of length 0
// is a dot. Without dashes (or with none longer than 0), a solid line.
static void graphics_stroke(GraphicsFrame *frame, const double *transform, const double *points,
                            int64_t count, bool closed, double thickness, const double color[4],
                            const double *dashes, int64_t dash_count, double width,
                            double height) {
    double total = 0.0;
    for (int64_t index = 0; index < dash_count; index++) {
        total += dashes[index] > 0.0 ? dashes[index] : 0.0;
    }
    if (dash_count <= 0 || total <= 0.0) {
        // (No round ends for a line narrower than 2 pixels, where they would
        // show as blobs.)
        graphics_polyline(frame, transform, points, count, closed, !closed && thickness >= 2.0,
                          thickness, color, width, height);
        return;
    }
    if (count < 2 || thickness <= 0.0 || color[3] <= 0.0) {
        return;
    }
    int64_t pattern = dash_count % 2 == 1 ? 2 * dash_count : dash_count;
    double half = thickness / 2.0;
    // The dash being drawn: its points so far.
    int64_t capacity = 16, made = 0;
    double *run = malloc((size_t)capacity * 2 * sizeof *run);
    int64_t part = 0;  // which length of the pattern, even ones drawn
    double left = dashes[0] > 0.0 ? dashes[0] : 0.0;  // of it, still to go
    bool drawing = true;
#define GRAPHICS_RUN_ADD(px, py)                                         \
    do {                                                                 \
        if (made == capacity) {                                          \
            capacity *= 2;                                               \
            run = realloc(run, (size_t)capacity * 2 * sizeof *run);      \
        }                                                                \
        run[2 * made] = (px);                                            \
        run[2 * made + 1] = (py);                                        \
        made++;                                                          \
    } while (0)
#define GRAPHICS_RUN_END()                                                                   \
    do {                                                                                     \
        if (made == 1) {                                                                     \
            graphics_dot(frame, transform, run[0], run[1], half, color, width, height);      \
        } else if (made > 1) {                                                               \
            graphics_polyline(frame, transform, run, made, false, true, thickness, color,    \
                              width, height);                                                \
        }                                                                                    \
        made = 0;                                                                            \
    } while (0)
    GRAPHICS_RUN_ADD(points[0], points[1]);
    int64_t sides = closed ? count : count - 1;
    for (int64_t index = 0; index < sides; index++) {
        const double *a = points + 2 * index;
        const double *b = points + 2 * ((index + 1) % count);
        double dx = b[0] - a[0], dy = b[1] - a[1];
        double length = sqrt(dx * dx + dy * dy);
        double done = 0.0;
        while (length - done > left) {
            // The current length of the pattern ends on this side.
            done += left;
            double x = a[0] + dx * done / length, y = a[1] + dy * done / length;
            if (drawing) {
                GRAPHICS_RUN_ADD(x, y);
                GRAPHICS_RUN_END();
            }
            part = (part + 1) % pattern;
            drawing = part % 2 == 0;
            left = dashes[part % dash_count];
            left = left > 0.0 ? left : 0.0;
            if (drawing) {
                GRAPHICS_RUN_ADD(x, y);
                if (left == 0.0) {
                    // A dot: drawn at once, then the gap.
                    GRAPHICS_RUN_END();
                    part = (part + 1) % pattern;
                    drawing = false;
                    left = dashes[part % dash_count];
                    left = left > 0.0 ? left : 0.0;
                }
            }
        }
        left -= length - done;
        if (drawing) {
            GRAPHICS_RUN_ADD(b[0], b[1]);
        }
    }
    if (drawing) {
        GRAPHICS_RUN_END();
    }
#undef GRAPHICS_RUN_ADD
#undef GRAPHICS_RUN_END
    free(run);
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

// Cuts the convex polygon `points` (`count` of them, room for twice as
// many in `out`) to the side where `level` (x y -> a number, as a, b, c in
// a x + b y + c) is not below 0. Gives the number of points left.
static int64_t graphics_cut(const double *points, int64_t count, const double level[3],
                            double *out) {
    int64_t made = 0;
    for (int64_t index = 0; index < count; index++) {
        const double *a = points + 2 * index;
        const double *b = points + 2 * ((index + 1) % count);
        double at_a = level[0] * a[0] + level[1] * a[1] + level[2];
        double at_b = level[0] * b[0] + level[1] * b[1] + level[2];
        if (at_a >= 0) {
            out[2 * made] = a[0];
            out[2 * made + 1] = a[1];
            made++;
        }
        if ((at_a >= 0) != (at_b >= 0)) {
            double part = at_a / (at_a - at_b);
            out[2 * made] = a[0] + (b[0] - a[0]) * part;
            out[2 * made + 1] = a[1] + (b[1] - a[1]) * part;
            made++;
        }
    }
    return made;
}

#define GRAPHICS_PI 3.14159265358979323846

// The color `count` colors (r g b a each) at `stops` give at `where` (0
// at the gradient's start, 1 at its end): the first before the first stop,
// the last after the last, and blended between two stops.
static void graphics_gradient_color(const double *colors, const double *stops, int64_t count,
                                    double where, double out[4]) {
    int64_t band = 0;
    while (band + 1 < count && where > stops[band + 1]) {
        band++;
    }
    const double *start = colors + 4 * band;
    if (band + 1 >= count || where <= stops[band]) {
        memcpy(out, where <= stops[band] ? start : colors + 4 * (count - 1), 4 * sizeof(double));
        return;
    }
    const double *end = colors + 4 * (band + 1);
    double span = stops[band + 1] - stops[band];
    double part = span > 0 ? (where - stops[band]) / span : 1.0;
    for (int channel = 0; channel < 4; channel++) {
        out[channel] = start[channel] + (end[channel] - start[channel]) * part;
    }
}

// The convex polygon `points` (`count` of them) filled, each point colored
// by `level` (a b c, as a x + b y + c) or, with `center`, by its distance
// from it over `reach`: where it is along the gradient, held a hair inside
// `from` and `to` so that two colors at one stop meet in a hard line.
static void graphics_gradient_fill(GraphicsFrame *frame, const double *transform,
                                   const double *points, int64_t count, const double *colors,
                                   const double *stops, int64_t colors_count, const double *level,
                                   const double *center, double reach, double from, double to,
                                   double width, double height) {
    if (count < 3) {
        return;
    }
    double (*colored)[4] = malloc((size_t)count * sizeof *colored);
    for (int64_t index = 0; index < count; index++) {
        double x = points[2 * index], y = points[2 * index + 1];
        double where = center ? hypot(x - center[0], y - center[1]) / reach
                              : level[0] * x + level[1] * y + level[2];
        where = fmax(where, from + 1e-9);
        where = fmin(where, to - 1e-9);
        graphics_gradient_color(colors, stops, colors_count, where, colored[index]);
    }
    for (int64_t index = 1; index + 1 < count; index++) {
        int64_t corners[3] = {0, index, index + 1};
        for (int corner = 0; corner < 3; corner++) {
            int64_t at = corners[corner];
            graphics_point_2d(frame, transform, points[2 * at], points[2 * at + 1], colored[at],
                              width, height, 0, 0, 0);
        }
    }
    free(colored);
}

// A rectangle (`box`: x y width height) with corners of `radius`, filled
// with a gradient through `count` colors (r g b a each) placed at `stops`
// (0 to 1, never going back). Linear (`radial` 0): along `angle` (radians:
// 0 left to right, pi/2 top to bottom) over a line as long as CSS's, so
// that the box's corners get the first and last colors; each band between
// two stops is the box cut by two lines, its points colored by where they
// are along the gradient. Radial: in circles out from `center` (parts of
// the width and height) to the farthest corner, as rings of small cells,
// each cut to the box.
static void graphics_gradient(GraphicsFrame *frame, const double *transform, const double *box,
                              double radius, double angle, int radial, const double *center,
                              const double *colors, const double *stops, int64_t count,
                              double width, double height) {
    if (count <= 0 || box[2] <= 0 || box[3] <= 0) {
        return;
    }
    int64_t total = 0;
    double *points = graphics_rounded(box, radius, &total);
    double *first = malloc((size_t)(4 * total + 8) * sizeof(double));
    double *second = malloc((size_t)(4 * total + 8) * sizeof(double));
    if (!radial) {
        double dx = cos(angle), dy = sin(angle);
        double length = fabs(box[2] * dx) + fabs(box[3] * dy);
        double cx = box[0] + box[2] / 2.0, cy = box[1] + box[3] / 2.0;
        // Where (x, y) is along the gradient: 0 at its start, 1 at its end.
        double along[3] = {dx / length, dy / length, 0.5 - (cx * dx + cy * dy) / length};
        // Bands: before the first stop, between each two, after the last.
        for (int64_t band = 0; band <= count; band++) {
            double from = band > 0 ? stops[band - 1] : -INFINITY;
            double to = band < count ? stops[band] : INFINITY;
            if (to <= from) {
                continue;
            }
            int64_t kept = total;
            const double *shape = points;
            if (from > -INFINITY) {
                double after[3] = {along[0], along[1], along[2] - from};
                kept = graphics_cut(shape, kept, after, first);
                shape = first;
            }
            if (to < INFINITY) {
                double before[3] = {-along[0], -along[1], to - along[2]};
                kept = graphics_cut(shape, kept, before, shape == first ? second : first);
                shape = shape == first ? second : first;
            }
            graphics_gradient_fill(frame, transform, shape, kept, colors, stops, count, along,
                                   NULL, 1.0, from, to, width, height);
        }
    } else {
        double middle[2] = {box[0] + box[2] * center[0], box[1] + box[3] * center[1]};
        double reach = 0;
        for (int corner = 0; corner < 4; corner++) {
            double cx = box[0] + (corner & 1 ? box[2] : 0), cy = box[1] + (corner & 2 ? box[3] : 0);
            double far = hypot(cx - middle[0], cy - middle[1]);
            reach = far > reach ? far : reach;
        }
        if (reach <= 0) {
            reach = 1;
        }
        // The box's edges as half planes (its outline turns one way).
        double (*edges)[3] = malloc((size_t)total * sizeof *edges);
        double inside_x = box[0] + box[2] / 2.0, inside_y = box[1] + box[3] / 2.0;
        for (int64_t index = 0; index < total; index++) {
            const double *a = points + 2 * index, *b = points + 2 * ((index + 1) % total);
            double nx = a[1] - b[1], ny = b[0] - a[0];
            double c = -(nx * a[0] + ny * a[1]);
            double sign = nx * inside_x + ny * inside_y + c >= 0 ? 1.0 : -1.0;
            edges[index][0] = nx * sign, edges[index][1] = ny * sign, edges[index][2] = c * sign;
        }
        // Ring edges: every stop, and steps in between small enough that
        // blending along straight cells looks round.
        enum { SIDES = 72, STEPS = 24 };
        double rings[2 * STEPS + 64];
        int64_t ring_count = 0;
        rings[ring_count++] = 0.0;
        for (int64_t step = 1; step <= STEPS; step++) {
            double at = (double)step / STEPS;
            for (int64_t stop = 0; stop < count && ring_count < STEPS + 60; stop++) {
                double placed = stops[stop];
                if (placed > rings[ring_count - 1] && placed < at) {
                    rings[ring_count++] = placed;
                }
            }
            rings[ring_count++] = at;
        }
        for (int64_t ring = 0; ring + 1 < ring_count; ring++) {
            double inner = rings[ring] * reach, outer = rings[ring + 1] * reach;
            // Colored at a hair inside the ring, so that two colors at the
            // same stop meet in a hard line.
            for (int64_t side = 0; side < SIDES; side++) {
                double a0 = 2.0 * GRAPHICS_PI * side / SIDES, a1 = 2.0 * GRAPHICS_PI * (side + 1) / SIDES;
                // Outer corners a little further out, so that the straight
                // edge still reaches the circle.
                double far = outer / cos(GRAPHICS_PI / SIDES);
                double near = inner / cos(GRAPHICS_PI / SIDES);
                double cell[8] = {
                    middle[0] + near * cos(a0), middle[1] + near * sin(a0),
                    middle[0] + far * cos(a0),  middle[1] + far * sin(a0),
                    middle[0] + far * cos(a1),  middle[1] + far * sin(a1),
                    middle[0] + near * cos(a1), middle[1] + near * sin(a1),
                };
                double low_x = INFINITY, high_x = -INFINITY, low_y = INFINITY, high_y = -INFINITY;
                for (int corner = 0; corner < 4; corner++) {
                    low_x = fmin(low_x, cell[2 * corner]), high_x = fmax(high_x, cell[2 * corner]);
                    low_y = fmin(low_y, cell[2 * corner + 1]);
                    high_y = fmax(high_y, cell[2 * corner + 1]);
                }
                if (high_x <= box[0] || low_x >= box[0] + box[2] || high_y <= box[1] ||
                    low_y >= box[1] + box[3]) {
                    continue;
                }
                int64_t kept = 4;
                memcpy(first, cell, sizeof cell);
                double *shape = first, *spare = second;
                for (int64_t edge = 0; edge < total && kept >= 3; edge++) {
                    kept = graphics_cut(shape, kept, edges[edge], spare);
                    double *swap = shape;
                    shape = spare, spare = swap;
                }
                if (kept < 3) {
                    continue;
                }
                graphics_gradient_fill(frame, transform, shape, kept, colors, stops, count, NULL,
                                       middle, reach, rings[ring], rings[ring + 1], width,
                                       height);
            }
        }
        free(edges);
    }
    free(first);
    free(second);
    free(points);
}

// Moves and stretches the box x y w h (in a 2D item's own space) so that
// its edges, once through `transform`, fall on whole pixels of the frame,
// when the transform neither turns nor slants it.
static void graphics_snap(const double *transform, double *x, double *y, double *w, double *h) {
    if (transform[1] != 0.0 || transform[2] != 0.0 || transform[0] == 0.0 || transform[3] == 0.0) {
        return;
    }
    double left = round(transform[0] * *x + transform[4]);
    double right = round(transform[0] * (*x + *w) + transform[4]);
    double top = round(transform[3] * *y + transform[5]);
    double bottom = round(transform[3] * (*y + *h) + transform[5]);
    *x = (left - transform[4]) / transform[0];
    *w = (right - left) / transform[0];
    *y = (top - transform[5]) / transform[3];
    *h = (bottom - top) / transform[3];
}

// An image (or the `part` of it: x y width height in its pixels, width
// below 0 for all of it) in the rectangle x y width height (a width below 0
// for the part's own size), tinted by `tint`. Unless `smooth`, each of its
// pixels shows as a sharp block (nearest-neighbour sampling, never a
// neighbour's pixel), its edges on whole pixels of the frame.
static void graphics_sprite(GraphicsFrame *frame, const double *transform, const double tint[4],
                            const GraphicsImage *image, const double *place, const double *part,
                            bool smooth, bool flip_x, bool flip_y, double width, double height) {
    double px = 0, py = 0, pw = image->width, ph = image->height;
    if (part[2] >= 0.0) {
        px = part[0], py = part[1], pw = part[2], ph = part[3];
    }
    double x = place[0], y = place[1];
    double w = place[2] >= 0.0 ? place[2] : pw;
    double h = place[3] >= 0.0 ? place[3] : ph;
    if (!smooth) {
        graphics_snap(transform, &x, &y, &w, &h);
    }
    double u0 = (image->x + px) / GRAPHICS_ATLAS, v0 = (image->y + py) / GRAPHICS_ATLAS;
    double u1 = (image->x + px + pw) / GRAPHICS_ATLAS, v1 = (image->y + py + ph) / GRAPHICS_ATLAS;
    if (flip_x) {
        double kept = u0;
        u0 = u1;
        u1 = kept;
    }
    if (flip_y) {
        double kept = v0;
        v0 = v1;
        v1 = kept;
    }
    const double box[4] = {x, y, w, h}, places[4] = {u0, v0, u1, v1};
    graphics_box_2d(frame, transform, box, 0.0, tint,
                    (smooth ? 1.0 : 3.0) + GRAPHICS_LAYER * image->layer, places, 0.0, width,
                    height);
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
// It fills `within` (left, top, width, height) of the surface's `width` by
// `height`.
static void graphics_camera(GraphicsCamera *camera, const double *values, const double within[4],
                            double width, double height) {
    double aspect = within[2] / within[3];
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
        0.0, 0.0, 0.0, 1.0,
    };
    double focal = 1.0 / tan(fov / 2.0);
    double projection[16] = {
        focal / aspect, 0.0, 0.0, 0.0,
        0.0, focal, 0.0, 0.0,
        0.0, 0.0, far / (near - far), -1.0,
        0.0, 0.0, near * far / (near - far), 0.0,
    };
    graphics_multiply(projection, view, camera->from_eye);
    // Scaled and moved in clip space to its part of the surface.
    double *matrix = camera->from_eye;
    double across = within[2] / width, down = within[3] / height;
    double middle = 2.0 * (within[0] + within[2] / 2.0) / width - 1.0;
    double center = 1.0 - 2.0 * (within[1] + within[3] / 2.0) / height;
    if (across != 1.0 || down != 1.0 || middle != 0.0 || center != 0.0) {
        for (int column = 0; column < 4; column++) {
            double w = matrix[column * 4 + 3];
            matrix[column * 4] = matrix[column * 4] * across + w * middle;
            matrix[column * 4 + 1] = matrix[column * 4 + 1] * down + w * center;
        }
    }
    const double to_eye[16] = {1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, -eye[0], -eye[1], -eye[2], 1};
    graphics_multiply(matrix, to_eye, camera->view_projection);
    camera->focal = focal * within[3] / 2.0;
    memcpy(camera->side, side, sizeof side);
    memcpy(camera->upward, upward, sizeof upward);
}

// A solid's material as the draw list gives it, with its image placed.
typedef struct GraphicsMaterial {
    double color[4];
    double specular, shininess;  // a physical one's: metalness, roughness
    double emissive;             // what the shaders do with it: see GRAPHICS_VERTEX_FLOATS
    const GraphicsImage *image;  // NULL for none
    bool smooth;                 // the image sampled smoothly, not pixelated
    bool two_sided;
    bool glow;
    bool casts;  // a shadow
} GraphicsMaterial;

// A material's flags, added up.
enum {
    GRAPHICS_EMISSIVE = 1,
    GRAPHICS_PIXELATED = 2,
    GRAPHICS_TWO_SIDED = 4,
    GRAPHICS_GLOW = 8,
    GRAPHICS_NO_SHADOW = 16,
    GRAPHICS_PHYSICAL = 32,
};

// How a segment is drawn (`GraphicsSegment.kind`).
enum {
    GRAPHICS_FLAT = 0,            // 2D: over what is there
    GRAPHICS_SOLID = 1,           // 3D, hidden by what is nearer
    GRAPHICS_SOLID_TWO_SIDED = 2,
    GRAPHICS_CLEAR_SOLID = 3,     // see-through: hides nothing behind it
    GRAPHICS_CLEAR_TWO_SIDED = 4,
    GRAPHICS_GLOWING = 5,         // adds its light to what is behind it
    GRAPHICS_GLOWING_TWO_SIDED = 6,
    GRAPHICS_KINDS = 7,
};

// The 3D scene being encoded.
typedef struct GraphicsScene3 {
    GraphicsFrame *frame;
    GraphicsCamera camera;
    double eye[3];
    double width, height;  // of the surface
    int32_t view;          // its uniforms
    bool filmic;
    uint32_t first;        // its first vertex
    bool plain;            // no solid so far must be put in another order
    bool shadowed;         // it wants shadows
    // The planes around what the camera sees: a b c d, a x + b y + c z + d
    // being how far inside a place seen from the eye is.
    double planes[6][4];
    struct GraphicsKeptShape *shape;  // the solid being encoded is a copy of it, or NULL
    bool hidden;           // and out of view: only its shadow may show
    uint64_t where;
    uint64_t number;       // of the scene, told from the others
} GraphicsScene3;

static GraphicsMaterial graphics_material(GraphicsFrame *frame, const double *values,
                                          const double tint[4]) {
    frame->pick = (int32_t)values[8];
    int flags = (int)values[6];
    GraphicsMaterial material = {
        .color = {values[0], values[1], values[2], values[3]},
        .specular = values[4],
        .shininess = flags & GRAPHICS_PHYSICAL ? values[5] : fmax(values[5], 1.0),
        .emissive = (flags & GRAPHICS_EMISSIVE    ? 1.0
                     : flags & GRAPHICS_PHYSICAL ? 2.0
                                                  : 0.0) +
                    (flags & GRAPHICS_GLOW ? 4.0 : 0.0),
        .image = graphics_material_image(values[7]),
        .smooth = !(flags & GRAPHICS_PIXELATED),
        .two_sided = (flags & GRAPHICS_TWO_SIDED) != 0,
        .glow = (flags & GRAPHICS_GLOW) != 0,
        .casts = !(flags & GRAPHICS_NO_SHADOW),
    };
    if (tint != NULL) {
        for (int index = 0; index < 4; index++) {
            material.color[index] *= tint[index];
        }
    }
    return material;
}

static double graphics_distance(const double a[3], const double b[3]) {
    double x = a[0] - b[0], y = a[1] - b[1], z = a[2] - b[2];
    return sqrt(x * x + y * y + z * z);
}

// The shapes 3D solids are copies of, known by what they are and their
// numbers: a scene draws the same ones frame after frame. One seen in a
// single frame may never come back (a flag waving, a wire swinging), so its
// corners go with the frame (`GraphicsFrame.loose`); from the second frame
// on, they are kept in `corners`, which the GPU has a copy of.
typedef struct GraphicsShape {  // being made
    float *corners;
    size_t count;
    size_t capacity;
    uint32_t *indices;  // three of its corners for each triangle
    size_t index_count;
    size_t index_capacity;
} GraphicsShape;

typedef struct GraphicsKeptShape {
    int32_t kind;
    int64_t count;     // of its numbers
    uint64_t hash;     // of them and its kind
    double *numbers;   // NULL until it is kept
    int32_t sides;     // how many a round one has
    GraphicsShape made;  // its corners until it is kept (none once their frame is over)
    size_t first;      // its first corner among the kept ones
    size_t corners;    // how many it has
    size_t first_index, indices;  // the same for its indices
    double center[3], reach;  // no corner is farther than this from its center
    bool skinned;      // a model's part that follows its joints: kept among the skins
    uint32_t loose_frame;  // the last frame it was among the loose ones of,
    size_t loose_index;    // and its first index there
    bool kept;
    uint32_t seen;     // the last frame it was in
    uint64_t scene;    // the last scene it was in, and its turn there
    uint32_t turn;
    struct GraphicsKeptShape *next;  // in its slot
} GraphicsKeptShape;

#define GRAPHICS_SHAPE_SLOTS 1024
#define GRAPHICS_SHAPE_MEMOS 256

static struct {
    GraphicsKeptShape *slots[GRAPHICS_SHAPE_SLOTS];
    float *corners;  // GRAPHICS_CORNER_FLOATS each, only added to within a generation
    size_t count;
    size_t capacity;
    uint32_t *indices;  // of those corners, only added to as well
    size_t index_count;
    size_t index_capacity;
    int32_t generation;  // bumped when shapes no longer drawn are taken out
    uint32_t frame;      // counts the frames encoded
    uint64_t scenes;     // counts the scenes encoded
    // The shapes of a draw list's items by their place in it, as
    // `instances` comes back to the same ones; good for one scene.
    struct {
        const double *numbers;
        uint64_t scene;
        int32_t sides;
        GraphicsKeptShape *shape;
    } memos[GRAPHICS_SHAPE_MEMOS];
} graphics_shapes = {.generation = 1};

// The parts of models that follow joints, kept for good:
// GRAPHICS_SKIN_FLOATS for each corner (those of any corner, then the four
// joints it follows, and how much of each), and their indices.
#define GRAPHICS_SKIN_FLOATS 16

static struct {
    float *corners;
    size_t count;
    size_t capacity;
    uint32_t *indices;
    size_t index_count;
    size_t index_capacity;
} graphics_skins;

// Room for `more` indices after the `count` there are.
static void graphics_index_room(uint32_t **indices, size_t *capacity, size_t count, size_t more) {
    if (count + more > *capacity) {
        *capacity = (count + more) * 2;
        *indices = realloc(*indices, *capacity * sizeof **indices);
    }
}

// The same for corners of `floats` each.
static void graphics_corner_room(float **corners, size_t *capacity, size_t count, size_t more,
                                 size_t floats) {
    if (count + more > *capacity) {
        *capacity = (count + more) * 2;
        *corners = realloc(*corners, *capacity * floats * sizeof **corners);
    }
}

// A kept shape's corners, or those just made, and its indices, which count
// from `*from`.
static const float *graphics_shape_corners(const GraphicsKeptShape *shape,
                                           const uint32_t **indices) {
    if (shape->kept) {
        *indices = graphics_shapes.indices + shape->first_index;
        return graphics_shapes.corners;
    }
    *indices = shape->made.indices;
    return shape->made.corners;
}

// The first index of `shape` among the frame's loose shapes, put there the
// first time.
static size_t graphics_shape_loose(GraphicsFrame *frame, GraphicsKeptShape *shape) {
    if (shape->loose_frame == graphics_shapes.frame) {
        return shape->loose_index;
    }
    const GraphicsShape *made = &shape->made;
    graphics_corner_room(&frame->loose, &frame->loose_capacity, frame->loose_count, made->count,
                         GRAPHICS_CORNER_FLOATS);
    graphics_index_room(&frame->loose_indices, &frame->loose_index_capacity,
                        frame->loose_index_count, made->index_count);
    memcpy(frame->loose + frame->loose_count * GRAPHICS_CORNER_FLOATS, made->corners,
           made->count * GRAPHICS_CORNER_FLOATS * sizeof(float));
    uint32_t *out = frame->loose_indices + frame->loose_index_count;
    for (size_t index = 0; index < made->index_count; index++) {
        out[index] = made->indices[index] + (uint32_t)frame->loose_count;
    }
    shape->loose_frame = graphics_shapes.frame;
    shape->loose_index = frame->loose_index_count;
    frame->loose_count += made->count;
    frame->loose_index_count += made->index_count;
    return shape->loose_index;
}

// The vertices from `first` on, or the last copy placed, are an item of the
// scene drawn as `kind`, around `center`.
static void graphics_item_done(GraphicsScene3 *scene, size_t first, int32_t kind, bool casts,
                               const double center[3]) {
    GraphicsFrame *frame = scene->frame;
    GraphicsKeptShape *shape = scene->shape;
    bool hidden = scene->hidden;
    scene->shape = NULL;
    scene->hidden = false;
    if ((shape == NULL && frame->vertex_count == first) || frame->picking) {
        return;
    }
    casts = casts && kind < GRAPHICS_CLEAR_SOLID;
    if (hidden && !casts) {
        frame->placed_count--;
        return;
    }
    if (kind != GRAPHICS_SOLID || !casts || shape != NULL) {
        scene->plain = false;
    }
    if (frame->item_count == frame->item_capacity) {
        frame->item_capacity = frame->item_capacity == 0 ? 64 : frame->item_capacity * 2;
        frame->items = realloc(frame->items, frame->item_capacity * sizeof *frame->items);
    }
    uint32_t index = (uint32_t)frame->item_count++;
    if (shape != NULL && shape->scene != scene->number) {
        shape->scene = scene->number;
        shape->turn = index;
    }
    frame->items[index] = (GraphicsItem){
        .shape = shape,
        .turn = shape != NULL ? shape->turn : index,
        .first = (uint32_t)(shape != NULL ? frame->placed_count - 1 : first),
        .count = (uint32_t)(shape != NULL ? 1 : frame->vertex_count - first),
        // Drawn in this order: what is out of view and only casts a shadow,
        // what is seen and casts one, the other solids, then what is
        // see-through, the farthest first.
        .order = hidden                       ? -1
                 : kind >= GRAPHICS_CLEAR_SOLID ? 4
                                                : (casts ? 0 : 2) + (kind == GRAPHICS_SOLID_TWO_SIDED),
        .kind = kind,
        .distance = graphics_distance(center, scene->eye),
        .index = index,
        .where = shape != NULL ? scene->where : 0,
    };
}

static void graphics_solid_done(GraphicsScene3 *scene, size_t first,
                                const GraphicsMaterial *material, const double center[3]) {
    bool clear = material->color[3] < 0.999 || (material->image != NULL && material->image->clear);
    int32_t kind = material->glow ? (material->two_sided ? GRAPHICS_GLOWING_TWO_SIDED : GRAPHICS_GLOWING)
                   : clear ? (material->two_sided ? GRAPHICS_CLEAR_TWO_SIDED : GRAPHICS_CLEAR_SOLID)
                           : (material->two_sided ? GRAPHICS_SOLID_TWO_SIDED : GRAPHICS_SOLID);
    graphics_item_done(scene, first, kind, material->casts, center);
}

// What a two-sided solid's vertices hold when a click looks for it.
#define GRAPHICS_PICK_TWO_SIDED 9.0f

static int graphics_item_order(const void *one, const void *two) {
    const GraphicsItem *a = one, *b = two;
    if (a->order != b->order) {
        return a->order < b->order ? -1 : 1;
    }
    if (a->order == 4 && a->distance != b->distance) {
        return a->distance > b->distance ? -1 : 1;
    }
    if (a->order != 4 && a->turn != b->turn) {
        return a->turn < b->turn ? -1 : 1;
    }
    return a->index < b->index ? -1 : 1;
}

static uint64_t graphics_mix(uint64_t hash, uint64_t bits) {
    hash = (hash ^ bits) * 0x9e3779b97f4a7c15u;
    return hash ^ (hash >> 32);
}

// The copy of a shape at `model` (which turns, moves and scales every way
// alike), stretched by `stretch` before, in `material`: GRAPHICS_COPY_FLOATS.
static void graphics_copy_of(const GraphicsScene3 *scene, const double model[16],
                             const GraphicsMaterial *material, const double stretch[3],
                             float out[GRAPHICS_COPY_FLOATS]) {
    for (int row = 0; row < 3; row++) {
        for (int column = 0; column < 3; column++) {
            out[row * 4 + column] = (float)model[column * 4 + row];
        }
        out[row * 4 + 3] = (float)(model[12 + row] - scene->eye[row]);
        out[12 + row] = (float)stretch[row];
    }
    for (int index = 0; index < 4; index++) {
        out[16 + index] = (float)material->color[index];
        out[20 + index] = 0;
    }
    out[15] = 0;
    if (material->image != NULL) {
        const GraphicsImage *image = material->image;
        out[20] = (float)image->x / GRAPHICS_ATLAS;
        out[21] = (float)image->y / GRAPHICS_ATLAS;
        out[22] = (float)image->width / GRAPHICS_ATLAS;
        out[23] = (float)image->height / GRAPHICS_ATLAS;
        out[15] = image->below > 0   ? 10.0f + (float)image->below / GRAPHICS_ATLAS
                  : material->smooth ? 1.0f
                                     : 3.0f;
        out[15] += (float)(GRAPHICS_LAYER * image->layer);
    }
    if (scene->frame->picking && material->two_sided) {
        out[15] = GRAPHICS_PICK_TWO_SIDED;
    }
    out[24] = (float)material->emissive;
    out[25] = (float)material->specular;
    out[26] = (float)material->shininess;
    out[27] = 0;
}

// Adds the `count` corners that `indices` say to the frame's vertices, as the
// copy `copy` of them: what the vertex shader does for the others.
static void graphics_copy_vertices(GraphicsScene3 *scene, const float copy[GRAPHICS_COPY_FLOATS],
                                   const float *corners, const uint32_t *indices, size_t count) {
    float *out = graphics_vertices_for(scene->frame, count);
    // The copy's matrix and the camera's as one.
    double near[16] = {0};
    for (int row = 0; row < 3; row++) {
        for (int column = 0; column < 4; column++) {
            near[column * 4 + row] =
                (double)copy[row * 4 + column] * (column < 3 ? copy[12 + column] : 1.0);
        }
    }
    near[15] = 1.0;
    double both[16];
    graphics_multiply(scene->camera.from_eye, near, both);
    float placed[16], turned[12], seen[16];
    for (int column = 0; column < 4; column++) {
        for (int row = 0; row < 4; row++) {
            seen[column * 4 + row] = (float)both[column * 4 + row];
            placed[column * 4 + row] =
                (float)(near[column * 4 + row] + (column == 3 && row < 3 ? scene->eye[row] : 0.0));
            if (column < 3) {
                turned[column * 4 + row] = row < 3 ? copy[row * 4 + column] : 0.0f;
            }
        }
    }
    for (size_t index = 0; index < count; index++) {
        const float *from = corners + (size_t)indices[index] * GRAPHICS_CORNER_FLOATS;
        float x = from[0], y = from[1], z = from[2];
        for (int row = 0; row < 4; row++) {
            out[row] = seen[row] * x + seen[4 + row] * y + seen[8 + row] * z + seen[12 + row];
            out[4 + row] = copy[16 + row];
        }
        out[8] = copy[20] + from[6] * copy[22];
        out[9] = copy[21] + from[7] * copy[23];
        out[10] = copy[15];
        out[11] = copy[24];
        for (int row = 0; row < 3; row++) {
            out[12 + row] = turned[row] * from[3] + turned[4 + row] * from[4] +
                            turned[8 + row] * from[5];
            out[16 + row] = placed[row] * x + placed[4 + row] * y + placed[8 + row] * z +
                            placed[12 + row];
        }
        out[15] = copy[25];
        out[19] = copy[26];
        out += GRAPHICS_VERTEX_FLOATS;
    }
}

// A segment for what comes next in the scene started by `start`, drawn as
// `kind`: the last one when it is empty, or when it draws vertices so and
// that is what comes (`copies` false).
static GraphicsSegment *graphics_scene_segment(GraphicsFrame *frame, const GraphicsSegment *start,
                                               int32_t kind, bool copies) {
    GraphicsSegment *last = &frame->segments[frame->segment_count - 1];
    if (last->count > 0 && (copies || last->copies > 0 || last->kind != kind)) {
        if (frame->segment_count == frame->segment_capacity) {
            frame->segment_capacity *= 2;
            frame->segments =
                realloc(frame->segments, frame->segment_capacity * sizeof *frame->segments);
        }
        last = &frame->segments[frame->segment_count++];
        *last = (GraphicsSegment){
            .first = (uint32_t)frame->vertex_count, .view = start->view, .cut = start->cut};
        memcpy(last->box, start->box, sizeof start->box);
    }
    last->kind = kind;
    return last;
}

// Copies of a shape with fewer corners than this in all go with the frame's
// vertices: that costs less than a draw of their own.
#define GRAPHICS_FEW_CORNERS 128

// The scene is complete: its items put in the order they are drawn in, as
// few segments as that takes, and what of them casts shadows.
static void graphics_scene_done(GraphicsScene3 *scene, bool shadows) {
    GraphicsFrame *frame = scene->frame;
    size_t segment = frame->segment_count - 1;
    uint32_t casting = frame->segments[segment].count;
    uint64_t cast = 0;
    // What casts is known by its shapes: not when some of it is vertices.
    bool known = !scene->plain || casting == 0;
    if (!scene->plain) {
        bool ordered = true;
        for (size_t index = 1; index < frame->item_count && ordered; index++) {
            ordered = graphics_item_order(&frame->items[index - 1], &frame->items[index]) < 0;
        }
        if (!ordered) {
            qsort(frame->items, frame->item_count, sizeof *frame->items, graphics_item_order);
        }
        size_t stride = GRAPHICS_VERTEX_FLOATS;
        size_t count = frame->vertex_count - scene->first;
        if (count > frame->ordered_capacity) {
            frame->ordered_capacity = count * 2;
            free(frame->ordered);
            frame->ordered = malloc(frame->ordered_capacity * stride * sizeof(float));
        }
        if (count > 0) {
            memcpy(frame->ordered, frame->vertices + scene->first * stride,
                   count * stride * sizeof(float));
        }
        if (frame->copy_count + frame->placed_count > frame->copy_capacity) {
            frame->copy_capacity = (frame->copy_count + frame->placed_count) * 2;
            frame->copies = realloc(frame->copies, frame->copy_capacity * GRAPHICS_COPY_FLOATS *
                                                       sizeof(float));
        }
        GraphicsSegment start = frame->segments[segment];
        frame->vertex_count = scene->first;
        frame->segments[segment].count = 0;
        casting = 0;
        size_t index = 0;
        while (index < frame->item_count) {
            const GraphicsItem *item = &frame->items[index];
            if (item->shape == NULL) {
                graphics_scene_segment(frame, &start, item->kind, false);
                float *out = graphics_vertices_for(frame, item->count);
                memcpy(out, frame->ordered + (item->first - scene->first) * stride,
                       item->count * stride * sizeof(float));
                casting += item->order < 2 ? item->count : 0;
                known = known && item->order >= 2;
                index++;
                continue;
            }
            if (item->order < 0 && !shadows) {
                index++;
                continue;
            }
            // Copies of one shape, one after the other.
            size_t end = index + 1;
            while (end < frame->item_count && frame->items[end].shape == item->shape &&
                   frame->items[end].order == item->order && frame->items[end].kind == item->kind) {
                end++;
            }
            GraphicsKeptShape *shape = item->shape;
            bool few = !shape->skinned && item->order >= 0 &&
                       (end - index) * shape->indices < GRAPHICS_FEW_CORNERS;
            // (Several shapes with few corners stay together, whatever their
            // kinds: `last` is theirs when it draws vertices as theirs are.)
            GraphicsSegment *last = graphics_scene_segment(frame, &start, item->kind, !few);
            const uint32_t *indices = NULL;
            const float *corners = few ? graphics_shape_corners(shape, &indices) : NULL;
            if (!few) {
                last->first = (uint32_t)(shape->kept ? shape->first_index
                                                     : graphics_shape_loose(frame, shape));
                last->count = (uint32_t)shape->indices;
                last->copies = (uint32_t)(end - index);
                last->copy_first = (uint32_t)frame->copy_count;
                last->casts = item->order < 0 ? 2 : item->order < 2;
                last->source = shape->skinned ? GRAPHICS_FROM_SKINS
                               : shape->kept  ? GRAPHICS_FROM_SHAPES
                                              : GRAPHICS_FROM_LOOSE;
            }
            for (; index < end; index++) {
                const GraphicsItem *each = &frame->items[index];
                const float *copy = frame->placed + (size_t)each->first * GRAPHICS_COPY_FLOATS;
                if (each->order < 2) {
                    // (In any order: the same ones make the same map.)
                    cast += graphics_mix(0x2545f4914f6cdd1du, each->where);
                }
                if (few) {
                    casting += each->order < 2 ? (uint32_t)shape->indices : 0;
                    graphics_copy_vertices(scene, copy, corners, indices, shape->indices);
                } else {
                    memcpy(frame->copies + frame->copy_count++ * GRAPHICS_COPY_FLOATS, copy,
                           GRAPHICS_COPY_FLOATS * sizeof(float));
                }
            }
        }
    }
    if (shadows) {
        frame->segments[segment].shadow_first = scene->first;
        frame->segments[segment].shadow_count = casting;
        frame->segments[segment].shadows = 1;
        const float *view = frame->views + (size_t)scene->view * GRAPHICS_VIEW_FLOATS;
        uint64_t map = cast;
        for (int index = 0; index < 16; index++) {
            uint32_t bits;
            memcpy(&bits, view + GRAPHICS_VIEW_SHADOW + index, sizeof bits);
            map = graphics_mix(map, bits);
        }
        frame->shadowed++;
        frame->shadow_map = known ? map : 0;
    }
}

// The planes around what the scene's camera sees.
static void graphics_planes(GraphicsScene3 *scene) {
    const double *m = scene->camera.from_eye;
    for (int plane = 0; plane < 6; plane++) {
        // Left, right, bottom, top (x and y from -w to w), near, far (z from
        // 0 to w).
        int row = plane / 2;
        double sign = plane % 2 == 0 ? 1.0 : -1.0, whole = plane == 4 ? 0.0 : 1.0;
        double *out = scene->planes[plane];
        for (int column = 0; column < 4; column++) {
            out[column] = whole * m[4 * column + 3] + sign * m[4 * column + row];
        }
        double length = sqrt(out[0] * out[0] + out[1] * out[1] + out[2] * out[2]);
        for (int column = 0; column < 4 && length > 0.0; column++) {
            out[column] /= length;
        }
    }
}

// Whether nothing within `reach` of `center` can be seen.
static bool graphics_out_of_view(const GraphicsScene3 *scene, const double center[3],
                                 double reach) {
    double x = center[0] - scene->eye[0], y = center[1] - scene->eye[1];
    double z = center[2] - scene->eye[2];
    for (int plane = 0; plane < 6; plane++) {
        const double *p = scene->planes[plane];
        if (p[0] * x + p[1] * y + p[2] * z + p[3] < -reach) {
            return true;
        }
    }
    return false;
}

// Where a copy at `model`, stretched by `stretch`, of what `about` tells is.
static uint64_t graphics_where(uint64_t about, const double model[16], const double stretch[3]) {
    uint64_t hash = about;
    for (int column = 0; column < 4; column++) {
        for (int row = 0; row < 3; row++) {
            uint64_t bits;
            memcpy(&bits, &model[4 * column + row], sizeof bits);
            hash = graphics_mix(hash, bits);
        }
    }
    for (int axis = 0; axis < 3; axis++) {
        uint64_t bits;
        memcpy(&bits, &stretch[axis], sizeof bits);
        hash = graphics_mix(hash, bits);
    }
    return hash;
}

// Places a copy of `shape`, its corners stretched by `stretch`, then through
// the matrix `model` (which turns, moves and scales every way alike): among
// the scene's copies, or, for a click, among the frame's vertices. Nothing of
// it when it cannot be seen, nor its shadow.
static void graphics_draw_shape(GraphicsScene3 *scene, const double model[16],
                                const GraphicsMaterial *material, GraphicsKeptShape *shape,
                                const double stretch[3]) {
    GraphicsFrame *frame = scene->frame;
    if (shape->indices == 0) {
        return;
    }
    if (frame->picking) {
        float copy[GRAPHICS_COPY_FLOATS];
        graphics_copy_of(scene, model, material, stretch, copy);
        const uint32_t *indices;
        const float *corners = graphics_shape_corners(shape, &indices);
        graphics_copy_vertices(scene, copy, corners, indices, shape->indices);
        return;
    }
    double center[3];
    double scale = sqrt(model[0] * model[0] + model[1] * model[1] + model[2] * model[2]);
    double most = fmax(fabs(stretch[0]), fmax(fabs(stretch[1]), fabs(stretch[2])));
    for (int row = 0; row < 3; row++) {
        center[row] = model[12 + row];
        for (int column = 0; column < 3; column++) {
            center[row] += model[4 * column + row] * shape->center[column] * stretch[column];
        }
    }
    bool hidden = graphics_out_of_view(scene, center, shape->reach * most * scale * 1.0001);
    if (hidden && !(scene->shadowed && material->casts)) {
        return;
    }
    if (frame->placed_count == frame->placed_capacity) {
        frame->placed_capacity = frame->placed_capacity == 0 ? 64 : frame->placed_capacity * 2;
        frame->placed = realloc(frame->placed, frame->placed_capacity * GRAPHICS_COPY_FLOATS *
                                                   sizeof(float));
    }
    graphics_copy_of(scene, model, material, stretch,
                     frame->placed + frame->placed_count++ * GRAPHICS_COPY_FLOATS);
    scene->shape = shape;
    scene->hidden = hidden;
    scene->where = scene->shadowed ? graphics_where(shape->hash, model, stretch) : 0;
}

// ----- Shapes ----------------------------------------------------------------------

typedef struct GraphicsPoint3 {
    double position[3];
    double normal[3];
    double u, v;
} GraphicsPoint3;

// Adds a corner; gives its index.
static uint32_t graphics_shape_point(GraphicsShape *shape, const GraphicsPoint3 *point) {
    graphics_corner_room(&shape->corners, &shape->capacity, shape->count, 1,
                         GRAPHICS_CORNER_FLOATS);
    float *out = shape->corners + shape->count * GRAPHICS_CORNER_FLOATS;
    for (int axis = 0; axis < 3; axis++) {
        out[axis] = (float)point->position[axis];
        out[3 + axis] = (float)point->normal[axis];
    }
    out[6] = (float)point->u;
    out[7] = (float)point->v;
    return (uint32_t)shape->count++;
}

// A triangle between three corners there are, unless two of them are in the
// same place.
static void graphics_shape_corner_triangle(GraphicsShape *shape, uint32_t a, uint32_t b,
                                           uint32_t c) {
    const uint32_t of[3] = {a, b, c};
    for (int side = 0; side < 3; side++) {
        const float *one = shape->corners + (size_t)of[side] * GRAPHICS_CORNER_FLOATS;
        const float *two = shape->corners + (size_t)of[(side + 1) % 3] * GRAPHICS_CORNER_FLOATS;
        double x = one[0] - two[0], y = one[1] - two[1], z = one[2] - two[2];
        if (x * x + y * y + z * z < 1e-18) {
            return;
        }
    }
    graphics_index_room(&shape->indices, &shape->index_capacity, shape->index_count, 3);
    for (int corner = 0; corner < 3; corner++) {
        shape->indices[shape->index_count++] = of[corner];
    }
}

static void graphics_shape_triangle(GraphicsShape *shape, const GraphicsPoint3 *a,
                                    const GraphicsPoint3 *b, const GraphicsPoint3 *c) {
    uint32_t first = graphics_shape_point(shape, a);
    graphics_shape_point(shape, b);
    graphics_shape_point(shape, c);
    graphics_shape_corner_triangle(shape, first, first + 1, first + 2);
}

static void graphics_shape_quad(GraphicsShape *shape, const GraphicsPoint3 *a,
                                const GraphicsPoint3 *b, const GraphicsPoint3 *c,
                                const GraphicsPoint3 *d) {
    uint32_t first = graphics_shape_point(shape, a);
    graphics_shape_point(shape, b);
    graphics_shape_point(shape, c);
    graphics_shape_point(shape, d);
    graphics_shape_corner_triangle(shape, first, first + 1, first + 2);
    graphics_shape_corner_triangle(shape, first, first + 2, first + 3);
}

// The patches between `rows` + 1 rows of `columns` + 1 corners there are,
// from `first` on: they share them.
static void graphics_shape_patches(GraphicsShape *shape, uint32_t first, int64_t rows,
                                   int64_t columns) {
    uint32_t across = (uint32_t)columns + 1;
    for (int64_t row = 0; row < rows; row++) {
        for (int64_t column = 0; column < columns; column++) {
            uint32_t a = first + (uint32_t)row * across + (uint32_t)column, b = a + across;
            graphics_shape_corner_triangle(shape, a, b, b + 1);
            graphics_shape_corner_triangle(shape, a, b + 1, a + 1);
        }
    }
}

// A surface of `rows` by `columns` patches, each corner from `at(row,
// column)`: rows go down, columns to the right as seen from outside.
typedef GraphicsPoint3 (*GraphicsPointAt)(const double *numbers, int row, int column);

static void graphics_shape_grid(GraphicsShape *shape, const double *numbers, int rows, int columns,
                                GraphicsPointAt at) {
    uint32_t first = (uint32_t)shape->count;
    for (int row = 0; row <= rows; row++) {
        for (int column = 0; column <= columns; column++) {
            GraphicsPoint3 point = at(numbers, row, column);
            graphics_shape_point(shape, &point);
        }
    }
    graphics_shape_patches(shape, first, rows, columns);
}

#define GRAPHICS_PI 3.14159265358979323846

// How many sides a round shape has around, as its item asks for: 48 unless
// the app says otherwise. What goes the other way (a sphere's rings, a
// torus's tube, a capsule's ends) follows.
static int graphics_sides(double wanted) {
    return wanted >= 3 ? (int)fmin(wanted, 512) : 3;
}

static int graphics_at_least(int value, int least) {
    return value > least ? value : least;
}

// A sphere of radius 1, from its top down; its number is its sides.
static GraphicsPoint3 graphics_sphere_at(const double *numbers, int row, int column) {
    int sides = graphics_sides(numbers[0]), rings = graphics_at_least(sides / 2, 2);
    double down = GRAPHICS_PI * row / rings;
    double around = 2 * GRAPHICS_PI * column / sides;
    double x = sin(down) * sin(around), y = cos(down), z = sin(down) * cos(around);
    return (GraphicsPoint3){
        {x, y, z}, {x, y, z}, (double)column / sides, (double)row / rings};
}

// (The other round shapes have three numbers, then their sides.)

// A cylinder's side: its radius at the top, at the bottom, its height.
static GraphicsPoint3 graphics_cylinder_at(const double *numbers, int row, int column) {
    int sides = graphics_sides(numbers[3]);
    double around = 2 * GRAPHICS_PI * column / sides;
    double radius = row == 0 ? numbers[0] : numbers[1];
    GraphicsPoint3 point = {
        {radius * sin(around), row == 0 ? numbers[2] / 2 : -numbers[2] / 2, radius * cos(around)},
        {sin(around) * numbers[2], numbers[1] - numbers[0], cos(around) * numbers[2]},
        (double)column / sides,
        row};
    graphics_normalize(point.normal);
    return point;
}

// A flat disc or ring of `sides` in x and z, facing up (`way` 1) or down
// (-1), at `y`.
static void graphics_shape_disc(GraphicsShape *shape, double inner, double outer, double y,
                                double way, int sides) {
    if (outer <= 0) {
        return;
    }
    for (int side = 0; side < sides; side++) {
        GraphicsPoint3 corners[4];
        for (int corner = 0; corner < 4; corner++) {
            double around =
                way * 2 * GRAPHICS_PI * (side + (corner == 1 || corner == 2)) / sides;
            double radius = corner < 2 ? outer : inner;
            double x = radius * sin(around), z = radius * cos(around);
            corners[corner] = (GraphicsPoint3){
                {x, y, z}, {0, way, 0}, 0.5 + x / outer / 2, 0.5 + way * z / outer / 2};
        }
        graphics_shape_quad(shape, &corners[0], &corners[1], &corners[2], &corners[3]);
    }
}

// How many patches go around a torus's tube.
static int graphics_torus_rows(int sides) {
    return graphics_at_least(sides / 2, 3);
}

// A torus around the y axis: the radius of its ring, then of its tube.
static GraphicsPoint3 graphics_torus_at(const double *numbers, int row, int column) {
    int sides = graphics_sides(numbers[3]), rows = graphics_torus_rows(sides);
    double around = 2 * GRAPHICS_PI * column / sides;
    // From the outside, over the bottom, the inside and the top.
    double turn = -2 * GRAPHICS_PI * row / rows;
    double out = cos(turn), up = sin(turn);
    double radius = numbers[0] + numbers[1] * out;
    return (GraphicsPoint3){{radius * sin(around), numbers[1] * up, radius * cos(around)},
                            {out * sin(around), up, out * cos(around)},
                            (double)column / sides,
                            (double)row / rows};
}

// How many rows of patches each end of a capsule has; there is one more
// between them.
static int graphics_capsule_rows(int sides) {
    return graphics_at_least(sides / 6, 2);
}

// A capsule around the y axis: its radius, and its height with its ends.
static GraphicsPoint3 graphics_capsule_at(const double *numbers, int row, int column) {
    int sides = graphics_sides(numbers[3]), rows = graphics_capsule_rows(sides);
    double radius = numbers[0], straight = fmax(numbers[1] - 2 * radius, 0) / 2;
    bool top = row <= rows;
    double down = GRAPHICS_PI / 2 * (top ? row : row - 1) / rows;
    double around = 2 * GRAPHICS_PI * column / sides;
    double x = sin(down) * sin(around), y = cos(down), z = sin(down) * cos(around);
    double at = radius * y + (top ? straight : -straight);
    double tall = 2 * (radius + straight);
    return (GraphicsPoint3){{radius * x, at, radius * z},
                            {x, y, z},
                            (double)column / sides,
                            tall > 0 ? 0.5 - at / tall : 0};
}

// A box with round corners and edges: each point of the box's faces is
// moved to `radius` from the smaller box inside.
#define GRAPHICS_ROUND_STEPS 5

static void graphics_shape_round_box(GraphicsShape *shape, const double size[3], double radius) {
    double half[3] = {size[0] / 2, size[1] / 2, size[2] / 2};
    radius = fmin(radius, fmin(half[0], fmin(half[1], half[2])));
    // Each face: the axis it faces, its side, then the axes going right and
    // up as seen from outside, and which way they go.
    static const int faces[6][5] = {{2, 1, 0, 1, 1},   {2, -1, 0, -1, 1}, {0, 1, 2, -1, 1},
                                    {0, -1, 2, 1, 1}, {1, 1, 0, 1, 2},   {1, -1, 0, 1, 2}};
    enum { LINES = 2 * GRAPHICS_ROUND_STEPS + 2 };
    for (int face = 0; face < 6; face++) {
        int out = faces[face][0], across = faces[face][2], up = faces[face][4];
        double side = faces[face][1], right = faces[face][3];
        double above = out == 1 ? -side : 1;  // the top's image goes up toward -z
        double lines[2][LINES];
        for (int step = 0; step <= GRAPHICS_ROUND_STEPS; step++) {
            double share = radius * tan(GRAPHICS_PI / 4 * step / GRAPHICS_ROUND_STEPS);
            for (int way = 0; way < 2; way++) {
                double reach = half[way == 0 ? across : up] - radius;
                lines[way][GRAPHICS_ROUND_STEPS - step] = -reach - share;
                lines[way][GRAPHICS_ROUND_STEPS + 1 + step] = reach + share;
            }
        }
        uint32_t first = (uint32_t)shape->count;
        // (Rows from the top down, as `graphics_shape_patches` wants them.)
        for (int row = LINES - 1; row >= 0; row--) {
            for (int column = 0; column < LINES; column++) {
                double x = lines[0][column], y = lines[1][row], point[3];
                point[out] = side * half[out];
                point[across] = right * x;
                point[up] = above * y;
                GraphicsPoint3 made;
                for (int axis = 0; axis < 3; axis++) {
                    double reach = half[axis] - radius;
                    double inner = fmin(fmax(point[axis], -reach), reach);
                    made.normal[axis] = point[axis] - inner;
                    point[axis] = inner;
                }
                graphics_normalize(made.normal);
                for (int axis = 0; axis < 3; axis++) {
                    made.position[axis] = point[axis] + radius * made.normal[axis];
                }
                made.u = 0.5 + x / (2 * half[across]);
                made.v = 0.5 - y / (2 * half[up]);
                graphics_shape_point(shape, &made);
            }
        }
        graphics_shape_patches(shape, first, LINES - 1, LINES - 1);
    }
}

// A flat face of `count` corners around its middle.
static void graphics_shape_face(GraphicsShape *shape, const double (*points)[3], int count) {
    double middle[3] = {0, 0, 0}, normal[3], first[3], second[3];
    for (int index = 0; index < count; index++) {
        for (int axis = 0; axis < 3; axis++) {
            middle[axis] += points[index][axis] / count;
        }
    }
    for (int axis = 0; axis < 3; axis++) {
        first[axis] = points[0][axis] - middle[axis];
        second[axis] = points[1][axis] - middle[axis];
    }
    graphics_cross(first, second, normal);
    graphics_normalize(normal);
    GraphicsPoint3 corners[5];
    for (int index = 0; index < count; index++) {
        double turn = 2 * GRAPHICS_PI * index / count;
        memcpy(corners[index].position, points[index], sizeof middle);
        memcpy(corners[index].normal, normal, sizeof normal);
        corners[index].u = 0.5 - sin(turn) / 2;
        corners[index].v = 0.5 - cos(turn) / 2;
    }
    for (int index = 1; index + 1 < count; index++) {
        graphics_shape_triangle(shape, &corners[0], &corners[index], &corners[index + 1]);
    }
}

// The solid of `faces` equal faces (4, 8, 12 or 20) whose corners are
// `radius` from its center.
static void graphics_shape_regular(GraphicsShape *shape, int faces, double radius) {
    static const double tetrahedron[4][3] = {{1, 1, 1}, {-1, -1, 1}, {-1, 1, -1}, {1, -1, -1}};
    static const double octahedron[6][3] = {{1, 0, 0},  {-1, 0, 0}, {0, 1, 0},
                                            {0, -1, 0}, {0, 0, 1},  {0, 0, -1}};
    const double g = 1.61803398874989484820;
    const double icosahedron[12][3] = {{-1, g, 0}, {1, g, 0},   {-1, -g, 0}, {1, -g, 0},
                                       {0, -1, g}, {0, 1, g},   {0, -1, -g}, {0, 1, -g},
                                       {g, 0, -1}, {g, 0, 1},   {-g, 0, -1}, {-g, 0, 1}};
    const double (*points)[3] = faces == 4 ? tetrahedron : faces == 8 ? octahedron : icosahedron;
    int count = faces == 4 ? 4 : faces == 8 ? 6 : 12;
    double apart = faces == 4 ? sqrt(8.0) : faces == 8 ? sqrt(2.0) : 2.0;
    // Every three corners next to each other are a face.
    double middles[20][3];
    int triangles[20][3];
    int found = 0;
    for (int a = 0; a < count; a++) {
        for (int b = a + 1; b < count; b++) {
            for (int c = b + 1; c < count && found < 20; c++) {
                if (fabs(graphics_distance(points[a], points[b]) - apart) > 1e-6 ||
                    fabs(graphics_distance(points[b], points[c]) - apart) > 1e-6 ||
                    fabs(graphics_distance(points[c], points[a]) - apart) > 1e-6) {
                    continue;
                }
                double first[3], second[3], normal[3];
                for (int axis = 0; axis < 3; axis++) {
                    first[axis] = points[b][axis] - points[a][axis];
                    second[axis] = points[c][axis] - points[a][axis];
                    middles[found][axis] = points[a][axis] + points[b][axis] + points[c][axis];
                }
                graphics_cross(first, second, normal);
                bool outward = normal[0] * points[a][0] + normal[1] * points[a][1] +
                                   normal[2] * points[a][2] > 0;
                triangles[found][0] = a;
                triangles[found][1] = outward ? b : c;
                triangles[found][2] = outward ? c : b;
                found++;
            }
        }
    }
    if (faces != 12) {
        for (int face = 0; face < found; face++) {
            double corners[3][3];
            for (int corner = 0; corner < 3; corner++) {
                memcpy(corners[corner], points[triangles[face][corner]], sizeof corners[corner]);
                graphics_normalize(corners[corner]);
                for (int axis = 0; axis < 3; axis++) {
                    corners[corner][axis] *= radius;
                }
            }
            graphics_shape_face(shape, (const double (*)[3])corners, 3);
        }
        return;
    }
    // A dodecahedron's corners are the middles of an icosahedron's faces,
    // the five around each of its corners making a face.
    for (int face = 0; face < found; face++) {
        graphics_normalize(middles[face]);
    }
    for (int corner = 0; corner < count; corner++) {
        double axis[3], across[3], up[3];
        memcpy(axis, points[corner], sizeof axis);
        graphics_normalize(axis);
        const double other[3] = {axis[1], axis[2], axis[0]};
        graphics_cross(axis, other, across);
        graphics_normalize(across);
        graphics_cross(axis, across, up);
        double around[5][3], turns[5];
        int made = 0;
        for (int face = 0; face < found && made < 5; face++) {
            const int *of = triangles[face];
            if (of[0] != corner && of[1] != corner && of[2] != corner) {
                continue;
            }
            const double *m = middles[face];
            double turn = atan2(m[0] * up[0] + m[1] * up[1] + m[2] * up[2],
                                m[0] * across[0] + m[1] * across[1] + m[2] * across[2]);
            int place = made++;
            while (place > 0 && turns[place - 1] > turn) {
                turns[place] = turns[place - 1];
                memcpy(around[place], around[place - 1], sizeof around[place]);
                place--;
            }
            turns[place] = turn;
            for (int at = 0; at < 3; at++) {
                around[place][at] = m[at] * radius;
            }
        }
        graphics_shape_face(shape, (const double (*)[3])around, 5);
    }
}

// A smooth curve through the `count` points at `points` (Catmull-Rom), at
// `share` of the way from point `index` to the next.
static void graphics_curve_at(const double *points, int64_t count, bool closed, int64_t index,
                              double share, double out[3]) {
    const double *near[4];
    for (int step = 0; step < 4; step++) {
        int64_t at = index - 1 + step;
        at = closed ? (at + count) % count : at < 0 ? 0 : at >= count ? count - 1 : at;
        near[step] = points + 3 * at;
    }
    double t = share, t2 = t * t, t3 = t2 * t;
    for (int axis = 0; axis < 3; axis++) {
        double a = near[0][axis], b = near[1][axis], c = near[2][axis], d = near[3][axis];
        out[axis] = 0.5 * (2 * b + (c - a) * t + (2 * a - 5 * b + 4 * c - d) * t2 +
                           (3 * b - a - 3 * c + d) * t3);
    }
}

// A tube of `radius` along the curve through `points`, its ends closed
// unless it comes back to its start.
static void graphics_shape_tube(GraphicsShape *shape, const double *points, int64_t count,
                                double radius, bool closed, int sides) {
    enum { STEPS = 8 };
    if (count < 2) {
        return;
    }
    int64_t rings = (closed ? count : count - 1) * STEPS + 1;
    GraphicsPoint3 *now = malloc((size_t)(sides + 1) * sizeof *now);
    uint32_t before = 0;  // the first corner of the ring before
    double across[3] = {0, 0, 0};
    double start_across[3] = {0, 0, 0}, twist = 0;
    // Twice around when closed: the first time finds how much the frame
    // carried along the curve has turned when it is back.
    for (int pass = closed ? 0 : 1; pass < 2; pass++) {
        for (int64_t ring = 0; ring < rings; ring++) {
            int64_t index = ring / STEPS;
            double share = (double)(ring % STEPS) / STEPS;
            if (!closed && index == count - 1) {
                index--;
                share = 1.0;
            }
            double at[3], ahead[3], behind[3], along[3];
            graphics_curve_at(points, count, closed, index % count, share, at);
            graphics_curve_at(points, count, closed, index % count, share + 0.01, ahead);
            graphics_curve_at(points, count, closed, index % count, share - 0.01, behind);
            for (int axis = 0; axis < 3; axis++) {
                along[axis] = ahead[axis] - behind[axis];
            }
            graphics_normalize(along);
            if (ring == 0) {
                const double up[3] = {0, fabs(along[1]) < 0.9 ? 1 : 0, fabs(along[1]) < 0.9 ? 0 : 1};
                graphics_cross(up, along, across);
                graphics_normalize(across);
                memcpy(start_across, across, sizeof across);
            } else {
                // Carried along: turned as little as it takes.
                double lean = across[0] * along[0] + across[1] * along[1] + across[2] * along[2];
                for (int axis = 0; axis < 3; axis++) {
                    across[axis] -= lean * along[axis];
                }
                graphics_normalize(across);
            }
            double up[3];
            graphics_cross(along, across, up);
            if (pass == 0) {
                if (ring == rings - 1) {
                    twist = atan2(start_across[0] * up[0] + start_across[1] * up[1] +
                                      start_across[2] * up[2],
                                  start_across[0] * across[0] + start_across[1] * across[1] +
                                      start_across[2] * across[2]);
                }
                continue;
            }
            double back = twist * ring / (rings - 1);
            for (int side = 0; side <= sides; side++) {
                double turn = 2 * GRAPHICS_PI * side / sides + back;
                for (int axis = 0; axis < 3; axis++) {
                    now[side].normal[axis] = cos(turn) * across[axis] + sin(turn) * up[axis];
                    now[side].position[axis] = at[axis] + radius * now[side].normal[axis];
                }
                now[side].u = (double)side / sides;
                now[side].v = (double)ring / (rings - 1);
            }
            uint32_t first = (uint32_t)shape->count;
            for (int side = 0; side <= sides; side++) {
                graphics_shape_point(shape, &now[side]);
            }
            for (uint32_t side = 0; ring > 0 && side < (uint32_t)sides; side++) {
                graphics_shape_corner_triangle(shape, before + side, before + side + 1,
                                               first + side + 1);
                graphics_shape_corner_triangle(shape, before + side, first + side + 1,
                                               first + side);
            }
            before = first;
            if (!closed && (ring == 0 || ring == rings - 1)) {
                double way = ring == 0 ? -1 : 1;
                GraphicsPoint3 middle = {.u = 0.5, .v = 0.5};
                memcpy(middle.position, at, sizeof at);
                for (int axis = 0; axis < 3; axis++) {
                    middle.normal[axis] = way * along[axis];
                }
                for (int side = 0; side < sides; side++) {
                    GraphicsPoint3 one = now[side], two = now[side + 1];
                    memcpy(one.normal, middle.normal, sizeof one.normal);
                    memcpy(two.normal, middle.normal, sizeof two.normal);
                    graphics_shape_triangle(shape, &middle, way > 0 ? &one : &two,
                                            way > 0 ? &two : &one);
                }
            }
        }
    }
    free(now);
}

// The faces of a box of side 1 from `first` to `last`, each with its whole
// image: front, back, right, left, top, bottom.
static void graphics_shape_box(GraphicsShape *shape, int first, int last) {
    // Each face: which way it faces, then across and up as seen from outside.
    static const double faces[6][9] = {
        {0, 0, 1, 1, 0, 0, 0, 1, 0},   {0, 0, -1, -1, 0, 0, 0, 1, 0},
        {1, 0, 0, 0, 0, -1, 0, 1, 0},  {-1, 0, 0, 0, 0, 1, 0, 1, 0},
        {0, 1, 0, 1, 0, 0, 0, 0, -1},  {0, -1, 0, 1, 0, 0, 0, 0, 1}};
    static const double places[4][2] = {{-1, -1}, {1, -1}, {1, 1}, {-1, 1}};
    for (int face = first; face <= last; face++) {
        GraphicsPoint3 corners[4];
        for (int corner = 0; corner < 4; corner++) {
            double right = places[corner][0], up = places[corner][1];
            for (int axis = 0; axis < 3; axis++) {
                corners[corner].position[axis] =
                    (faces[face][axis] + right * faces[face][3 + axis] +
                     up * faces[face][6 + axis]) / 2;
                corners[corner].normal[axis] = faces[face][axis];
            }
            corners[corner].u = (right + 1) / 2;
            corners[corner].v = (1 - up) / 2;
        }
        graphics_shape_quad(shape, &corners[0], &corners[1], &corners[2], &corners[3]);
    }
}

// A mesh: `count` points and `triangles` triangles of indices into them,
// counterclockwise seen from outside. Each triangle is lit flat, unless
// there is a normal for each point (`normals`), or `smooth` averages those
// of the triangles that share it. `places` are the points' places on the
// image, x and y from 0 to 1 (NULL: each triangle's corners at its top left,
// top right and bottom left, when it is `pictured`).
static void graphics_shape_mesh(GraphicsShape *shape, const double *points, int64_t count,
                                const double *indices, int64_t triangles, bool smooth,
                                const double *normals, const double *places, bool pictured) {
    double *averaged = NULL;
    if (smooth && normals == NULL) {
        averaged = calloc((size_t)count * 3 + 1, sizeof *averaged);
        normals = averaged;
    }
    // Its triangles share its points when each has all it needs: a normal,
    // and a place on the image.
    bool shared = normals != NULL && (places != NULL || !pictured);
    graphics_corner_room(&shape->corners, &shape->capacity, 0,
                         (size_t)(shared ? count : 3 * triangles) + 1, GRAPHICS_CORNER_FLOATS);
    graphics_index_room(&shape->indices, &shape->index_capacity, 0, (size_t)(3 * triangles) + 1);
    // When averaging, the first time adds up the normals.
    for (int pass = averaged != NULL ? 0 : 1; pass < 2; pass++) {
        if (pass == 1 && shared) {
            for (int64_t point = 0; point < count; point++) {
                float *out = shape->corners + shape->count++ * GRAPHICS_CORNER_FLOATS;
                double own[3];
                memcpy(own, normals + 3 * point, sizeof own);
                graphics_normalize(own);
                for (int axis = 0; axis < 3; axis++) {
                    out[axis] = (float)points[3 * point + axis];
                    out[3 + axis] = (float)own[axis];
                }
                out[6] = places != NULL ? (float)places[2 * point] : 0;
                out[7] = places != NULL ? (float)places[2 * point + 1] : 0;
            }
        }
        for (int64_t triangle = 0; triangle < triangles; triangle++) {
            const double *of[3];
            int64_t at[3];
            bool valid = true;
            for (int corner = 0; corner < 3; corner++) {
                double index = indices[3 * triangle + corner];
                valid = valid && index >= 0 && index < (double)count;
                at[corner] = valid ? (int64_t)index : 0;
                of[corner] = points + 3 * at[corner];
            }
            if (!valid) {
                continue;
            }
            if (pass == 1 && shared) {
                for (int corner = 0; corner < 3; corner++) {
                    shape->indices[shape->index_count++] = (uint32_t)at[corner];
                }
                continue;
            }
            double first[3], second[3], normal[3];
            for (int axis = 0; axis < 3; axis++) {
                first[axis] = of[1][axis] - of[0][axis];
                second[axis] = of[2][axis] - of[0][axis];
            }
            graphics_cross(first, second, normal);
            if (pass == 0) {
                for (int corner = 0; corner < 3; corner++) {
                    for (int axis = 0; axis < 3; axis++) {
                        averaged[3 * at[corner] + axis] += normal[axis];
                    }
                }
                continue;
            }
            graphics_normalize(normal);
            for (int corner = 0; corner < 3; corner++) {
                shape->indices[shape->index_count++] = (uint32_t)shape->count;
                float *out = shape->corners + shape->count++ * GRAPHICS_CORNER_FLOATS;
                double own[3];
                memcpy(own, normals != NULL ? normals + 3 * at[corner] : normal, sizeof own);
                graphics_normalize(own);
                for (int axis = 0; axis < 3; axis++) {
                    out[axis] = (float)of[corner][axis];
                    out[3 + axis] = (float)own[axis];
                }
                out[6] = places != NULL ? (float)places[2 * at[corner]] : corner == 1;
                out[7] = places != NULL ? (float)places[2 * at[corner] + 1] : corner == 2;
            }
        }
    }
    free(averaged);
}

// What a shape is (its `kind`, that of a shape item for the first ones), and
// what its numbers are.
enum {
    GRAPHICS_SHAPE_SPHERE = 0,    // sides (radius 1)
    GRAPHICS_SHAPE_ROUND_BOX = 1, // width height depth corner_radius
    GRAPHICS_SHAPE_CYLINDER = 2,  // top_radius bottom_radius height sides
    GRAPHICS_SHAPE_TORUS = 3,     // radius tube 0 sides
    GRAPHICS_SHAPE_CAPSULE = 4,   // radius height 0 sides
    GRAPHICS_SHAPE_RING = 5,      // inner outer 0 sides
    GRAPHICS_SHAPE_REGULAR = 6,   // faces radius
    GRAPHICS_SHAPE_TUBE = 7,      // radius closed sides count points
    GRAPHICS_SHAPE_MESH = 8,      // a mesh item's, from `smooth` on
    GRAPHICS_SHAPE_BOX = 9,       // (side 1)
    GRAPHICS_SHAPE_PLANE = 10,    // (side 1)
    // A mesh without places on an image, for a material without one.
    GRAPHICS_SHAPE_PLAIN_MESH = 11,
    // A model's part: its address; 1 as in its file, 0 as posed; then the
    // animation and the moment it is posed at.
    GRAPHICS_SHAPE_MODEL = 12,
};

static void graphics_shape_model(GraphicsShape *shape, const double *numbers);

// Makes the corners of the shape of `kind` with these numbers, `sides` around
// when it is round.
static void graphics_shape_make(GraphicsShape *shape, int32_t kind, const double *numbers,
                                int32_t sides) {
    shape->count = 0;
    shape->index_count = 0;
    // The first ones' numbers with the sides they get.
    double own[4] = {0, 0, 0, sides};
    if (kind == GRAPHICS_SHAPE_SPHERE) {
        own[0] = sides;
    } else if (kind >= GRAPHICS_SHAPE_CYLINDER && kind <= GRAPHICS_SHAPE_RING) {
        memcpy(own, numbers, 3 * sizeof *own);
    }
    switch (kind) {
    case GRAPHICS_SHAPE_SPHERE:
        graphics_shape_grid(shape, own, graphics_at_least(sides / 2, 2), sides,
                            graphics_sphere_at);
        break;
    case GRAPHICS_SHAPE_ROUND_BOX:
        graphics_shape_round_box(shape, numbers, numbers[3]);
        break;
    case GRAPHICS_SHAPE_CYLINDER:
        graphics_shape_grid(shape, own, 1, sides, graphics_cylinder_at);
        graphics_shape_disc(shape, 0, numbers[0], numbers[2] / 2, 1, sides);
        graphics_shape_disc(shape, 0, numbers[1], -numbers[2] / 2, -1, sides);
        break;
    case GRAPHICS_SHAPE_TORUS:
        graphics_shape_grid(shape, own, graphics_torus_rows(sides), sides, graphics_torus_at);
        break;
    case GRAPHICS_SHAPE_CAPSULE:
        graphics_shape_grid(shape, own, 2 * graphics_capsule_rows(sides) + 1, sides,
                            graphics_capsule_at);
        break;
    case GRAPHICS_SHAPE_RING:
        graphics_shape_disc(shape, fmin(numbers[0], numbers[1]), numbers[1], 0, 1, sides);
        break;
    case GRAPHICS_SHAPE_REGULAR:
        graphics_shape_regular(shape, (int)numbers[0], numbers[1]);
        break;
    case GRAPHICS_SHAPE_TUBE:
        graphics_shape_tube(shape, numbers + 4, (int64_t)numbers[3], numbers[0], numbers[1] != 0.0,
                            sides);
        break;
    case GRAPHICS_SHAPE_MESH:
    case GRAPHICS_SHAPE_PLAIN_MESH: {
        // smooth count points triangles indices count normals count places
        int64_t count = (int64_t)numbers[1];
        const double *points = numbers + 2;
        int64_t triangles = (int64_t)points[3 * count];
        const double *indices = points + 3 * count + 1;
        int64_t turned = (int64_t)indices[3 * triangles];
        const double *normals = indices + 3 * triangles + 1;
        int64_t located = (int64_t)normals[3 * turned];
        const double *places = normals + 3 * turned + 1;
        graphics_shape_mesh(shape, points, count, indices, triangles, numbers[0] != 0.0,
                            turned >= count && count > 0 ? normals : NULL,
                            located >= count && count > 0 ? places : NULL,
                            kind == GRAPHICS_SHAPE_MESH);
        break;
    }
    case GRAPHICS_SHAPE_BOX:
        graphics_shape_box(shape, 0, 5);
        break;
    case GRAPHICS_SHAPE_PLANE:
        // The top of the unit box: stretched by 0 along y, down to the middle.
        graphics_shape_box(shape, 4, 4);
        break;
    case GRAPHICS_SHAPE_MODEL:
        graphics_shape_model(shape, numbers);
        break;
    default:
        break;
    }
}

// The middle of the box around `count` corners of `floats` each, and how far
// from it they go.
static void graphics_reach(const float *corners, size_t count, size_t floats, double center[3],
                           double *reach) {
    float low[3] = {0, 0, 0}, high[3] = {0, 0, 0};
    for (size_t index = 0; index < count; index++) {
        const float *corner = corners + index * floats;
        for (int axis = 0; axis < 3; axis++) {
            low[axis] = index == 0 || corner[axis] < low[axis] ? corner[axis] : low[axis];
            high[axis] = index == 0 || corner[axis] > high[axis] ? corner[axis] : high[axis];
        }
    }
    double farthest = 0;
    for (int axis = 0; axis < 3; axis++) {
        center[axis] = ((double)low[axis] + high[axis]) / 2;
    }
    for (size_t index = 0; index < count; index++) {
        const float *corner = corners + index * floats;
        double x = corner[0] - center[0], y = corner[1] - center[1], z = corner[2] - center[2];
        farthest = fmax(farthest, x * x + y * y + z * z);
    }
    *reach = sqrt(farthest);
}

// Puts `shape`'s corners among the kept ones.
static void graphics_shape_keep(GraphicsKeptShape *shape, const double *numbers) {
    GraphicsShape *made = &shape->made;
    graphics_corner_room(&graphics_shapes.corners, &graphics_shapes.capacity,
                         graphics_shapes.count, made->count, GRAPHICS_CORNER_FLOATS);
    graphics_index_room(&graphics_shapes.indices, &graphics_shapes.index_capacity,
                        graphics_shapes.index_count, made->index_count);
    if (made->index_count > 0) {
        memcpy(graphics_shapes.corners + graphics_shapes.count * GRAPHICS_CORNER_FLOATS,
               made->corners, made->count * GRAPHICS_CORNER_FLOATS * sizeof(float));
    }
    for (size_t index = 0; index < made->index_count; index++) {
        graphics_shapes.indices[graphics_shapes.index_count + index] =
            made->indices[index] + (uint32_t)graphics_shapes.count;
    }
    shape->first = graphics_shapes.count;
    shape->first_index = graphics_shapes.index_count;
    graphics_shapes.count += made->count;
    graphics_shapes.index_count += made->index_count;
    free(made->corners);
    free(made->indices);
    *made = (GraphicsShape){0};
    shape->numbers = malloc((size_t)(shape->count + 1) * sizeof *numbers);
    memcpy(shape->numbers, numbers, (size_t)shape->count * sizeof *numbers);
    shape->kept = true;
}

// A hash of `count` numbers, from `seed`: four at a time.
static uint64_t graphics_numbers_hash(const double *numbers, int64_t count, uint64_t seed) {
    static const uint64_t odd = 0x9e3779b97f4a7c15u;
    uint64_t lanes[4] = {seed ^ odd, seed + odd, seed ^ (odd << 7), seed - odd};
    int64_t at = 0;
    for (; at + 4 <= count; at += 4) {
        uint64_t bits[4];
        memcpy(bits, numbers + at, sizeof bits);
        for (int lane = 0; lane < 4; lane++) {
            uint64_t mixed = (lanes[lane] ^ bits[lane]) * odd;
            lanes[lane] = mixed ^ (mixed >> 29);
        }
    }
    uint64_t hash = graphics_mix(seed, (uint64_t)count);
    for (; at < count; at++) {
        uint64_t bits;
        memcpy(&bits, &numbers[at], sizeof bits);
        hash = graphics_mix(hash, bits);
    }
    for (int lane = 0; lane < 4; lane++) {
        hash = graphics_mix(hash, lanes[lane]);
    }
    return hash;
}

// How long ago a shape may have been in a frame to be kept when it comes
// again; the pose of a model must have been in the one before.
#define GRAPHICS_SHAPE_AGAIN 16

// The shape of `kind` with these numbers and `sides` (0 for one without),
// its corners made or kept.
static GraphicsKeptShape *graphics_shape(const GraphicsScene3 *scene, int32_t kind,
                                         const double *numbers, int64_t count, int32_t sides) {
    // (A model's are not in the list.)
    bool listed = kind != GRAPHICS_SHAPE_MODEL;
    size_t memo = ((uintptr_t)numbers / sizeof *numbers) % GRAPHICS_SHAPE_MEMOS;
    if (listed && graphics_shapes.memos[memo].numbers == numbers &&
        graphics_shapes.memos[memo].scene == scene->number &&
        graphics_shapes.memos[memo].sides == sides) {
        return graphics_shapes.memos[memo].shape;
    }
    uint64_t hash = graphics_numbers_hash(numbers, count,
                                          (uint64_t)kind * 1024 + (uint64_t)(uint32_t)sides);
    GraphicsKeptShape **slot = &graphics_shapes.slots[(hash ^ (hash >> 32)) % GRAPHICS_SHAPE_SLOTS];
    GraphicsKeptShape *shape = *slot;
    while (shape != NULL &&
           !(shape->hash == hash && shape->kind == kind && shape->count == count &&
             shape->sides == sides &&
             (shape->numbers == NULL ||
              memcmp(shape->numbers, numbers, (size_t)count * sizeof *numbers) == 0))) {
        shape = shape->next;
    }
    bool again = shape != NULL;
    if (!again) {
        shape = calloc(1, sizeof *shape);
        shape->kind = kind;
        shape->count = count;
        shape->sides = sides;
        shape->hash = hash;
        shape->next = *slot;
        *slot = shape;
    }
    if (!shape->kept) {
        if (shape->made.corners == NULL) {
            graphics_shape_make(&shape->made, kind, numbers, sides);
            shape->corners = shape->made.count;
            shape->indices = shape->made.index_count;
            graphics_reach(shape->made.corners, shape->made.count, GRAPHICS_CORNER_FLOATS,
                           shape->center, &shape->reach);
        }
        uint32_t ago = graphics_shapes.frame - shape->seen;
        bool posed = kind == GRAPHICS_SHAPE_MODEL && numbers[1] == 0.0;
        if (again && ago > 0 && ago <= (posed ? 1 : GRAPHICS_SHAPE_AGAIN) &&
            !scene->frame->picking) {
            graphics_shape_keep(shape, numbers);
        }
    }
    if (!scene->frame->picking) {
        shape->seen = graphics_shapes.frame;
    }
    if (listed) {
        graphics_shapes.memos[memo].numbers = numbers;
        graphics_shapes.memos[memo].scene = scene->number;
        graphics_shapes.memos[memo].sides = sides;
        graphics_shapes.memos[memo].shape = shape;
    }
    return shape;
}

static void graphics_shape_free(GraphicsKeptShape *shape) {
    free(shape->numbers);
    free(shape->made.corners);
    free(shape->made.indices);
    free(shape);
}

// How many sides a round solid gets when the app does not say: `most` when
// it is near, fewer when it is small or far, as many as it takes for its
// outline to be less than a quarter of a pixel from round. `radius` is that
// of what is round, and `around` how far the solid goes from `center`.
static int32_t graphics_fitting_sides(const GraphicsScene3 *scene, double wanted,
                                      const double center[3], double radius, double around,
                                      int32_t most) {
    if (wanted > 0.0) {
        return graphics_sides(wanted);
    }
    static const int32_t steps[] = {12, 16, 24, 32};
    double distance = graphics_distance(center, scene->eye) - around;
    if (distance <= 0.0) {
        return most;
    }
    double pixels = scene->camera.focal * graphics_density * radius / distance;
    // A side is 2 sin(pi / n) of the radius wide, and its middle
    // 1 - cos(pi / n) of it inside.
    double needed = 4.44 * sqrt(pixels);
    for (size_t index = 0; index < sizeof steps / sizeof *steps; index++) {
        if (needed <= steps[index] && steps[index] < most) {
            return steps[index];
        }
    }
    return most;
}

// Shapes in none of this many frames are forgotten: at once when they were
// not kept, else when they are most of what is kept, and at least
// GRAPHICS_SHAPES_STALE corners.
#define GRAPHICS_SHAPE_FRAMES 600
#define GRAPHICS_SHAPES_STALE (256 * 1024)

// Another frame starts.
static void graphics_shapes_frame(void) {
    uint32_t now = ++graphics_shapes.frame;
    size_t stale = 0;
    for (size_t slot = 0; slot < GRAPHICS_SHAPE_SLOTS; slot++) {
        GraphicsKeptShape **at = &graphics_shapes.slots[slot];
        while (*at != NULL) {
            GraphicsKeptShape *shape = *at;
            bool old = now - shape->seen > GRAPHICS_SHAPE_FRAMES;
            if (shape->kept) {
                stale += old ? shape->corners : 0;
            } else if (old) {
                *at = shape->next;
                graphics_shape_free(shape);
                continue;
            } else {
                free(shape->made.corners);
                free(shape->made.indices);
                shape->made = (GraphicsShape){0};
            }
            at = &shape->next;
        }
    }
    if (stale < GRAPHICS_SHAPES_STALE || stale < graphics_shapes.count / 2) {
        return;
    }
    size_t stride = GRAPHICS_CORNER_FLOATS * sizeof(float);
    size_t capacity = graphics_shapes.count - stale + 1, count = 0;
    size_t index_capacity = graphics_shapes.index_count + 1, index_count = 0;
    float *corners = malloc(capacity * stride);
    uint32_t *indices = malloc(index_capacity * sizeof *indices);
    for (size_t slot = 0; slot < GRAPHICS_SHAPE_SLOTS; slot++) {
        GraphicsKeptShape **at = &graphics_shapes.slots[slot];
        while (*at != NULL) {
            GraphicsKeptShape *shape = *at;
            if (shape->kept && now - shape->seen > GRAPHICS_SHAPE_FRAMES) {
                *at = shape->next;
                graphics_shape_free(shape);
                continue;
            }
            if (shape->kept) {
                memcpy(corners + count * GRAPHICS_CORNER_FLOATS,
                       graphics_shapes.corners + shape->first * GRAPHICS_CORNER_FLOATS,
                       shape->corners * stride);
                const uint32_t *from = graphics_shapes.indices + shape->first_index;
                for (size_t index = 0; index < shape->indices; index++) {
                    indices[index_count + index] =
                        (uint32_t)(from[index] - shape->first + count);
                }
                shape->first = count;
                shape->first_index = index_count;
                count += shape->corners;
                index_count += shape->indices;
            }
            at = &shape->next;
        }
    }
    free(graphics_shapes.corners);
    free(graphics_shapes.indices);
    graphics_shapes.corners = corners;
    graphics_shapes.count = count;
    graphics_shapes.capacity = capacity;
    graphics_shapes.indices = indices;
    graphics_shapes.index_count = index_count;
    graphics_shapes.index_capacity = index_capacity;
    graphics_shapes.generation++;
}

// A vertex of a 3D item that takes no light, at `world`.
static void graphics_unlit(GraphicsFrame *frame, const double clip[4], const double color[4],
                           const double world[3], double u, double v, double textured, bool glow) {
    GraphicsVertex vertex = {
        .clip = {clip[0], clip[1], clip[2], clip[3]},
        .color = {color[0], color[1], color[2], color[3]},
        .u = u,
        .v = v,
        .textured = textured,
        .emissive = glow ? 5.0 : 1.0,
        .world = {world[0], world[1], world[2]},
        .shininess = 1.0,
    };
    graphics_vertex(frame, &vertex);
}

// A point of the world in clip space, through the camera.
static void graphics_clip_of(const GraphicsCamera *camera, const double world[3], double clip[4]) {
    const double *matrix = camera->view_projection;
    for (int row = 0; row < 4; row++) {
        clip[row] = matrix[row] * world[0] + matrix[4 + row] * world[1] +
                    matrix[8 + row] * world[2] + matrix[12 + row];
    }
}

static void graphics_point_through(const double model[16], const double point[3], double out[3]) {
    for (int row = 0; row < 3; row++) {
        out[row] = model[row] * point[0] + model[4 + row] * point[1] + model[8 + row] * point[2] +
                   model[12 + row];
    }
}

// A line through `count` points, `thick` pixels wide however far it is.
static void graphics_line_3d(GraphicsScene3 *scene, const double model[16], const double *points,
                             int64_t count, bool closed, double thick, const double color[4],
                             bool glow, double middle[3]) {
    double sum[3] = {0, 0, 0};
    for (int64_t index = 0; index < count; index++) {
        double world[2][3], clip[2][4];
        graphics_point_through(model, points + 3 * index, world[0]);
        for (int axis = 0; axis < 3; axis++) {
            sum[axis] += world[0][axis] / (double)count;
        }
        if (index + 1 == count && (!closed || count < 3)) {
            break;
        }
        graphics_point_through(model, points + 3 * ((index + 1) % count), world[1]);
        graphics_clip_of(&scene->camera, world[0], clip[0]);
        graphics_clip_of(&scene->camera, world[1], clip[1]);
        // Cut where it comes nearer than the camera sees.
        if (clip[0][2] <= 0 && clip[1][2] <= 0) {
            continue;
        }
        for (int end = 0; end < 2; end++) {
            if (clip[end][2] < 0) {
                double share = clip[end][2] / (clip[end][2] - clip[1 - end][2]);
                for (int row = 0; row < 4; row++) {
                    clip[end][row] += (clip[1 - end][row] - clip[end][row]) * share;
                }
                for (int row = 0; row < 3; row++) {
                    world[end][row] += (world[1 - end][row] - world[end][row]) * share;
                }
            }
        }
        double places[2][2];
        for (int end = 0; end < 2; end++) {
            places[end][0] = clip[end][0] / clip[end][3] * scene->width / 2;
            places[end][1] = clip[end][1] / clip[end][3] * scene->height / 2;
        }
        double x = places[1][0] - places[0][0], y = places[1][1] - places[0][1];
        double length = sqrt(x * x + y * y);
        if (length < 1e-9) {
            continue;
        }
        x *= thick / 2 / length, y *= thick / 2 / length;
        // Longer by half its width, so that turns have no notch.
        double extra = color[3] >= 0.999 && !glow && count > 2 ? 1 : 0;
        double corners[4][4];
        const double ways[4][3] = {{0, -1, -1}, {1, 1, -1}, {1, 1, 1}, {0, -1, 1}};
        for (int corner = 0; corner < 4; corner++) {
            int end = (int)ways[corner][0];
            double along = ways[corner][1] * extra, side = ways[corner][2], w = clip[end][3];
            corners[corner][0] = clip[end][0] + (x * along - y * side) * 2 / scene->width * w;
            corners[corner][1] = clip[end][1] + (y * along + x * side) * 2 / scene->height * w;
            corners[corner][2] = clip[end][2];
            corners[corner][3] = w;
        }
        static const int order[6] = {0, 1, 2, 0, 2, 3};
        for (int at = 0; at < 6; at++) {
            int corner = order[at];
            graphics_unlit(scene->frame, corners[corner], color, world[corner == 1 || corner == 2],
                           0, 0, 0, glow);
        }
    }
    memcpy(middle, sum, sizeof sum);
}

// An image facing the eye, `width` by `height` metres around `center`,
// turned by `turn` radians.
static void graphics_sprite_3d(GraphicsScene3 *scene, const double center[3], double width,
                               double height, double turn, const double color[4],
                               const GraphicsImage *image, bool smooth, bool glow) {
    double across = cos(turn), up = sin(turn);
    static const double places[6][2] = {{-1, -1}, {1, -1}, {1, 1}, {-1, -1}, {1, 1}, {-1, 1}};
    for (int corner = 0; corner < 6; corner++) {
        double x = places[corner][0] * width / 2, y = places[corner][1] * height / 2;
        double right = x * across - y * up, above = x * up + y * across;
        double world[3], clip[4];
        for (int axis = 0; axis < 3; axis++) {
            world[axis] = center[axis] + scene->camera.side[axis] * right +
                          scene->camera.upward[axis] * above;
        }
        graphics_clip_of(&scene->camera, world, clip);
        double u = 0, v = 0;
        if (image != NULL) {
            u = (image->x + (places[corner][0] + 1) / 2 * image->width) / GRAPHICS_ATLAS;
            v = (image->y + (1 - places[corner][1]) / 2 * image->height) / GRAPHICS_ATLAS;
        }
        graphics_unlit(scene->frame, clip, color, world, u, v,
                       image == NULL ? 0.0
                                     : (smooth ? 1.0 : 3.0) + GRAPHICS_LAYER * image->layer,
                       glow);
    }
}

// ----- Models (glTF) ---------------------------------------------------------------

// A part of a model: triangles with one material. One that does not move, or
// whose node alone does, is a shape as any other (`GRAPHICS_SHAPE_MODEL`);
// the GPU moves the corners of one that follows joints; those of the few
// others (which take other shapes, or have a mirroring node) are computed
// here.
typedef struct GraphicsModelPart {
    double color[4];
    double specular, shininess, emissive;
    String *texture;  // the base color image's bytes, or NULL
    String *bumps;    // the normal map's, or NULL
    double bumps_scale;
    // As they are in the file: its vertices (as corners), the one each of its
    // triangles' corners is, how far each shape it can take moves them (a
    // position and a normal, 6 floats), and the four joints each follows, and
    // how much.
    const cgltf_node *node;
    float *vertices, *shapes, *weights;
    uint32_t *taken;
    uint16_t *joints;
    size_t vertex_count, taken_count, shape_count;
    bool two_sided, flat;
    // Of one that follows joints: where each was bound (16 floats), the
    // corners that follow it (a center and how far from it they go, 4
    // numbers), and its corners among the skins.
    float *bound;
    double *reaches;
    GraphicsKeptShape skin;
    // Where its joints are in the frame `joints_frame`.
    uint32_t joints_frame;
    int64_t joints_pose;
    size_t first_joint;
} GraphicsModelPart;

// A model read from a glTF file (binary .glb, or .gltf with its buffers in
// data: URIs), known by its bytes like an image; read once, kept.
typedef struct GraphicsModel {
    const String *bytes;
    int64_t length;
    uint64_t sample;
    GraphicsModelPart *parts;
    size_t part_count;
    // Of a model with animations: the file, its nodes as they stand at rest,
    // and the moment its corners are at (-1 for at rest).
    cgltf_data *data;
    cgltf_node *rest;
    cgltf_float **rest_weights;
    int64_t animation;
    double moment;
    float *places;  // where each node is then, 16 floats
    int64_t pose;   // counts the moments it was moved to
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

// Reads the triangles of `node`, then of its children, into `model`'s parts,
// as they are in the file.
static void graphics_model_node(GraphicsModel *model, const cgltf_node *node) {
    for (cgltf_size index = 0; node->mesh != NULL && index < node->mesh->primitives_count;
         index++) {
        const cgltf_primitive *primitive = &node->mesh->primitives[index];
        if (primitive->type != cgltf_primitive_type_triangles) {
            continue;
        }
        const cgltf_accessor *positions = NULL, *normals = NULL, *surfaces = NULL;
        const cgltf_accessor *joints = NULL, *weights = NULL;
        for (cgltf_size at = 0; at < primitive->attributes_count; at++) {
            const cgltf_attribute *attribute = &primitive->attributes[at];
            if (attribute->type == cgltf_attribute_type_position) {
                positions = attribute->data;
            } else if (attribute->type == cgltf_attribute_type_normal) {
                normals = attribute->data;
            } else if (attribute->index != 0) {
                // Other sets than the first are not used.
            } else if (attribute->type == cgltf_attribute_type_texcoord) {
                surfaces = attribute->data;
            } else if (attribute->type == cgltf_attribute_type_joints) {
                joints = attribute->data;
            } else if (attribute->type == cgltf_attribute_type_weights) {
                weights = attribute->data;
            }
        }
        if (positions == NULL) {
            continue;
        }
        size_t vertices = positions->count;
        cgltf_size count =
            primitive->indices != NULL ? primitive->indices->count : positions->count;
        count -= count % 3;
        GraphicsModelPart part = {
            .color = {1, 1, 1, 1},
            .specular = 0.2,
            .shininess = 32.0,
            .bumps_scale = 1.0,
            .node = node,
            .vertices = calloc(vertices + 1, 8 * sizeof(float)),
            .taken = malloc((count + 1) * sizeof(uint32_t)),
            .vertex_count = vertices,
            .taken_count = count,
            .shape_count = primitive->targets_count,
            .flat = normals == NULL,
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
            if (material->normal_texture.texture != NULL) {
                part.bumps = graphics_model_image(material->normal_texture.texture->image);
                part.bumps_scale = material->normal_texture.scale;
            }
            if (material->unlit) {
                part.emissive = 1.0;
            }
            part.two_sided = material->double_sided;
        }
        for (size_t vertex = 0; vertex < vertices; vertex++) {
            float *out = part.vertices + vertex * 8;
            cgltf_accessor_read_float(positions, vertex, out, 3);
            if (normals != NULL) {
                cgltf_accessor_read_float(normals, vertex, out + 3, 3);
            }
            cgltf_float uv[2] = {0, 0};
            if (surfaces != NULL) {
                cgltf_accessor_read_float(surfaces, vertex, uv, 2);
            }
            // The atlas cannot repeat an image: places outside it are held
            // at its edge.
            out[6] = uv[0] < 0 ? 0.0f : uv[0] > 1 ? 1.0f : uv[0];
            out[7] = uv[1] < 0 ? 0.0f : uv[1] > 1 ? 1.0f : uv[1];
        }
        for (size_t corner = 0; corner < count; corner++) {
            size_t vertex = primitive->indices != NULL
                                ? cgltf_accessor_read_index(primitive->indices, corner)
                                : corner;
            part.taken[corner] = (uint32_t)(vertex < vertices ? vertex : 0);
        }
        if (part.shape_count > 0) {
            part.shapes = calloc(part.shape_count * vertices + 1, 6 * sizeof(float));
            for (size_t shape = 0; shape < part.shape_count; shape++) {
                const cgltf_morph_target *target = &primitive->targets[shape];
                for (cgltf_size at = 0; at < target->attributes_count; at++) {
                    const cgltf_attribute *moved = &target->attributes[at];
                    int place = moved->type == cgltf_attribute_type_position ? 0
                                : moved->type == cgltf_attribute_type_normal ? 3
                                                                             : -1;
                    for (size_t vertex = 0; place >= 0 && vertex < vertices; vertex++) {
                        cgltf_accessor_read_float(
                            moved->data, vertex,
                            part.shapes + (shape * vertices + vertex) * 6 + place, 3);
                    }
                }
            }
        }
        if (node->skin != NULL && joints != NULL && weights != NULL) {
            part.joints = calloc(vertices + 1, 4 * sizeof *part.joints);
            part.weights = calloc(vertices + 1, 4 * sizeof *part.weights);
            for (size_t vertex = 0; vertex < vertices; vertex++) {
                cgltf_uint four[4] = {0, 0, 0, 0};
                float *much = part.weights + vertex * 4;
                cgltf_accessor_read_uint(joints, vertex, four, 4);
                cgltf_accessor_read_float(weights, vertex, much, 4);
                float all = much[0] + much[1] + much[2] + much[3];
                for (int at = 0; at < 4; at++) {
                    part.joints[vertex * 4 + at] =
                        (uint16_t)(four[at] < node->skin->joints_count ? four[at] : 0);
                    much[at] = all > 0 ? much[at] / all : at == 0 ? 1.0f : 0.0f;
                }
            }
        }
        model->parts = realloc(model->parts, (model->part_count + 1) * sizeof *model->parts);
        model->parts[model->part_count++] = part;
    }
    for (cgltf_size index = 0; index < node->children_count; index++) {
        graphics_model_node(model, node->children[index]);
    }
}

// The cofactors of a matrix's turn (its inverse, transposed, times its
// determinant), which normals go through, and the determinant, below 0 for
// a matrix that mirrors.
static double graphics_model_cofactor(const float *m, double cofactor[9]) {
#define GRAPHICS_AT(r, c) ((double)m[4 * ((c) % 3) + (r) % 3])
    for (int row = 0; row < 3; row++) {
        for (int column = 0; column < 3; column++) {
            // m by columns: row r, column c is m[4 c + r].
            cofactor[3 * row + column] =
                GRAPHICS_AT(row + 1, column + 1) * GRAPHICS_AT(row + 2, column + 2) -
                GRAPHICS_AT(row + 1, column + 2) * GRAPHICS_AT(row + 2, column + 1);
        }
    }
    return GRAPHICS_AT(0, 0) * cofactor[0] + GRAPHICS_AT(0, 1) * cofactor[1] +
           GRAPHICS_AT(0, 2) * cofactor[2];
#undef GRAPHICS_AT
}

// Where each node of a model is, its parents' places before its own.
static void graphics_model_place(const cgltf_data *data, const cgltf_node *node, float *places,
                                 const float *parent) {
    float *out = places + 16 * (node - data->nodes), own[16];
    cgltf_node_transform_local(node, own);
    for (int column = 0; column < 4; column++) {
        for (int row = 0; row < 4; row++) {
            float sum = parent == NULL ? own[4 * column + row] : 0.0f;
            for (int at = 0; parent != NULL && at < 4; at++) {
                sum += parent[4 * at + row] * own[4 * column + at];
            }
            out[4 * column + row] = sum;
        }
    }
    for (cgltf_size child = 0; child < node->children_count; child++) {
        graphics_model_place(data, node->children[child], places, out);
    }
}

static void graphics_model_places(GraphicsModel *model, const cgltf_data *data) {
    if (model->places == NULL) {
        model->places = calloc(data->nodes_count + 1, 16 * sizeof *model->places);
    }
    for (cgltf_size at = 0; at < data->nodes_count; at++) {
        if (data->nodes[at].parent == NULL) {
            graphics_model_place(data, &data->nodes[at], model->places, NULL);
        }
    }
    model->pose++;
}

// Where joint `joint` of a part takes what follows it, from where it was
// bound: a matrix by columns.
static void graphics_joint_place(const GraphicsModel *model, const cgltf_data *data,
                                 const GraphicsModelPart *part, size_t joint, float out[16]) {
    const float *place = model->places + 16 * (part->node->skin->joints[joint] - data->nodes);
    const float *bound = part->bound + 16 * joint;
    for (int column = 0; column < 4; column++) {
        for (int row = 0; row < 4; row++) {
            float sum = 0;
            for (int at = 0; at < 4; at++) {
                sum += place[4 * at + row] * bound[4 * column + at];
            }
            out[4 * column + row] = sum;
        }
    }
}

// Makes a part's triangles in `made` from its vertices, with its node (or the
// joints they follow) and its shapes as they are now, in the model's own
// space; or in the node's own when `own`.
static void graphics_model_pose(const GraphicsModel *model, const cgltf_data *data,
                                const GraphicsModelPart *part, bool own, GraphicsShape *made) {
    const cgltf_node *node = part->node;
    cgltf_float whole[16] = {1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1};
    if (!own) {
        memcpy(whole, model->places + 16 * (node - data->nodes), sizeof whole);
    }
    double cofactor[9];
    bool mirrored = graphics_model_cofactor(whole, cofactor) < 0;
    float *joints = NULL;
    if (part->joints != NULL && !own) {
        const cgltf_skin *skin = node->skin;
        joints = malloc((skin->joints_count + 1) * 16 * sizeof *joints);
        for (cgltf_size joint = 0; joint < skin->joints_count; joint++) {
            graphics_joint_place(model, data, part, joint, joints + 16 * joint);
        }
        mirrored = false;
    }
    const cgltf_float *shares = node->weights_count > 0 ? node->weights : node->mesh->weights;
    size_t share_count = node->weights_count > 0 ? node->weights_count : node->mesh->weights_count;
    float *placed = malloc((part->vertex_count + 1) * 8 * sizeof *placed);
    for (size_t vertex = 0; vertex < part->vertex_count; vertex++) {
        const float *from = part->vertices + vertex * 8;
        float *out = placed + vertex * 8;
        float point[6];
        memcpy(point, from, sizeof point);
        for (size_t shape = 0; shape < part->shape_count && shape < share_count; shape++) {
            const float *moved = part->shapes + (shape * part->vertex_count + vertex) * 6;
            for (int at = 0; shares[shape] != 0 && at < 6; at++) {
                point[at] += shares[shape] * moved[at];
            }
        }
        float mixed[16];
        const float *m = whole;
        if (joints != NULL) {
            memset(mixed, 0, sizeof mixed);
            for (int each = 0; each < 4; each++) {
                float much = part->weights[vertex * 4 + each];
                const float *joint = joints + (size_t)part->joints[vertex * 4 + each] * 16;
                for (int at = 0; much > 0 && at < 16; at++) {
                    mixed[at] += much * joint[at];
                }
            }
            m = mixed;
            graphics_model_cofactor(m, cofactor);
        }
        double turned[3];
        for (int row = 0; row < 3; row++) {
            out[row] = m[row] * point[0] + m[4 + row] * point[1] + m[8 + row] * point[2] +
                       m[12 + row];
            turned[row] = cofactor[3 * row] * point[3] + cofactor[3 * row + 1] * point[4] +
                          cofactor[3 * row + 2] * point[5];
        }
        if (!part->flat) {
            graphics_normalize(turned);
        }
        for (int row = 0; row < 3; row++) {
            out[3 + row] = (float)turned[row];
        }
        out[6] = from[6];
        out[7] = from[7];
    }
    free(joints);
    size_t triangles = part->taken_count / 3;
    size_t count = part->flat ? 3 * triangles : part->vertex_count;
    size_t sides = part->two_sided ? 2 : 1;
    made->count = made->index_count = 0;
    graphics_corner_room(&made->corners, &made->capacity, 0, sides * count + 1,
                         GRAPHICS_CORNER_FLOATS);
    graphics_index_room(&made->indices, &made->index_capacity, 0, sides * 3 * triangles + 1);
    for (size_t corner = 0; corner < 3 * triangles; corner++) {
        // A mirroring matrix turns the triangles over: corners 1 and 2 of
        // each swap places.
        size_t within = corner % 3;
        size_t taken = mirrored && within > 0 ? corner - within + (3 - within) : corner;
        made->indices[corner] = part->flat ? (uint32_t)corner : part->taken[taken];
        if (part->flat) {
            memcpy(made->corners + corner * 8, placed + (size_t)part->taken[taken] * 8,
                   8 * sizeof(float));
        }
    }
    if (!part->flat) {
        memcpy(made->corners, placed, count * 8 * sizeof(float));
    }
    free(placed);
    made->count = count;
    made->index_count = 3 * triangles;
    // Without normals: each triangle's own.
    for (size_t first = 0; part->flat && first + 2 < made->count; first += 3) {
        float *a = made->corners + first * 8, *b = a + 8, *c = b + 8;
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
    // Seen from both sides: each triangle again, turned over.
    if (part->two_sided) {
        for (size_t corner = 0; corner < count; corner++) {
            float *to = made->corners + (count + corner) * 8;
            memcpy(to, made->corners + corner * 8, 8 * sizeof(float));
            for (int axis = 3; axis < 6; axis++) {
                to[axis] = -to[axis];
            }
        }
        for (size_t corner = 0; corner < 3 * triangles; corner++) {
            size_t within = corner % 3;
            made->indices[3 * triangles + corner] =
                (uint32_t)count + made->indices[corner - within + (3 - within) % 3];
        }
        made->count *= 2;
        made->index_count *= 2;
    }
}

// Puts a part that follows joints among the skins, once.
static void graphics_model_skin(GraphicsModelPart *part) {
    GraphicsShape made = {0};
    graphics_model_pose(NULL, NULL, part, true, &made);
    size_t first = graphics_skins.count;
    graphics_corner_room(&graphics_skins.corners, &graphics_skins.capacity, first, made.count,
                         GRAPHICS_SKIN_FLOATS);
    graphics_index_room(&graphics_skins.indices, &graphics_skins.index_capacity,
                        graphics_skins.index_count, made.index_count);
    for (size_t corner = 0; corner < made.count; corner++) {
        float *out = graphics_skins.corners + (first + corner) * GRAPHICS_SKIN_FLOATS;
        memcpy(out, made.corners + corner * GRAPHICS_CORNER_FLOATS,
               GRAPHICS_CORNER_FLOATS * sizeof *out);
        size_t vertex = corner % part->vertex_count;
        for (int each = 0; each < 4; each++) {
            out[8 + each] = part->joints[vertex * 4 + each];
            out[12 + each] = part->weights[vertex * 4 + each];
        }
    }
    for (size_t index = 0; index < made.index_count; index++) {
        graphics_skins.indices[graphics_skins.index_count + index] =
            made.indices[index] + (uint32_t)first;
    }
    part->skin = (GraphicsKeptShape){
        .kind = GRAPHICS_SHAPE_MODEL,
        .kept = true,
        .skinned = true,
        .first = first,
        .corners = made.count,
        .first_index = graphics_skins.index_count,
        .indices = made.index_count,
    };
    graphics_skins.count += made.count;
    graphics_skins.index_count += made.index_count;
    free(made.corners);
    free(made.indices);
    // How far what follows each joint goes.
    size_t joints = part->node->skin->joints_count;
    part->reaches = calloc(joints + 1, 4 * sizeof *part->reaches);
    float *followers = malloc((part->vertex_count + 1) * 3 * sizeof *followers);
    for (size_t joint = 0; joint < joints; joint++) {
        size_t count = 0;
        for (size_t at = 0; at < 4 * part->vertex_count; at++) {
            if (part->joints[at] == joint && part->weights[at] > 0) {
                memcpy(followers + 3 * count, part->vertices + (at / 4) * 8, 3 * sizeof *followers);
                count += count < part->vertex_count;
            }
        }
        double *reach = part->reaches + 4 * joint;
        reach[3] = -1;  // nothing follows it
        if (count > 0) {
            graphics_reach(followers, count, 3, reach, &reach[3]);
        }
    }
    free(followers);
}

// Puts where the part's joints are now among the frame's, once a frame for
// each moment, and how far its corners go then in its `skin`.
static void graphics_model_joints(GraphicsFrame *frame, const GraphicsModel *model,
                                  GraphicsModelPart *part) {
    if (part->joints_frame == graphics_shapes.frame && part->joints_pose == model->pose) {
        return;
    }
    size_t count = part->node->skin->joints_count;
    graphics_corner_room(&frame->joints, &frame->joint_capacity, frame->joint_count, count,
                         GRAPHICS_JOINT_FLOATS);
    double low[3] = {0, 0, 0}, high[3] = {0, 0, 0};
    bool any = false;
    uint64_t hash = graphics_mix(0x51ab, (uint64_t)part->skin.first + 1);
    for (size_t joint = 0; joint < count; joint++) {
        float place[16];
        graphics_joint_place(model, model->data, part, joint, place);
        float *out = frame->joints + (frame->joint_count + joint) * GRAPHICS_JOINT_FLOATS;
        double most = 0;
        for (int column = 0; column < 4; column++) {
            double length = 0;
            for (int row = 0; row < 3; row++) {
                out[4 * row + column] = place[4 * column + row];
                length += (double)place[4 * column + row] * place[4 * column + row];
                uint32_t bits;
                memcpy(&bits, &place[4 * column + row], sizeof bits);
                hash = graphics_mix(hash, bits);
            }
            // (No less than how much it stretches any way.)
            most += column < 3 ? length : 0;
        }
        const double *reach = part->reaches + 4 * joint;
        if (reach[3] < 0) {
            continue;
        }
        double around = reach[3] * sqrt(most);
        for (int row = 0; row < 3; row++) {
            double at = place[row] * reach[0] + place[4 + row] * reach[1] +
                        place[8 + row] * reach[2] + place[12 + row];
            low[row] = !any || at - around < low[row] ? at - around : low[row];
            high[row] = !any || at + around > high[row] ? at + around : high[row];
        }
        any = true;
    }
    double reach = 0;
    for (int axis = 0; axis < 3; axis++) {
        part->skin.center[axis] = (low[axis] + high[axis]) / 2;
        reach += (high[axis] - low[axis]) * (high[axis] - low[axis]) / 4;
    }
    part->skin.reach = sqrt(reach);
    part->skin.hash = hash;
    part->first_joint = frame->joint_count;
    part->joints_frame = graphics_shapes.frame;
    part->joints_pose = model->pose;
    frame->joint_count += count;
}

// Reads `size` numbers of a sampler at its key `key` (0 the value, -1 and 1
// the tangents of a cubic one).
static void graphics_key_read(const cgltf_animation_sampler *sampler, size_t key, int which,
                              size_t size, float *into) {
    size_t at = sampler->interpolation == cgltf_interpolation_type_cubic_spline
                    ? key * 3 + (size_t)(1 + which)
                    : key;
    if (sampler->output->type == cgltf_type_scalar) {
        // The shares of a mesh's shapes: one number after another.
        for (size_t each = 0; each < size; each++) {
            into[each] = 0;
            cgltf_accessor_read_float(sampler->output, at * size + each, into + each, 1);
        }
    } else {
        cgltf_accessor_read_float(sampler->output, at, into, size);
    }
}

// The `size` numbers of `sampler` at `moment`, in `into`.
static void graphics_sampled(const cgltf_animation_sampler *sampler, double moment, size_t size,
                             bool turns, float *into) {
    size_t keys = sampler->input->count, low = 0, high = keys;
    if (keys == 0) {
        return;
    }
    // The last key not after the moment.
    while (low + 1 < high) {
        size_t middle = (low + high) / 2;
        float time = 0;
        cgltf_accessor_read_float(sampler->input, middle, &time, 1);
        if (time <= moment) low = middle; else high = middle;
    }
    float before = 0, after = 0;
    cgltf_accessor_read_float(sampler->input, low, &before, 1);
    graphics_key_read(sampler, low, 0, size, into);
    if (low + 1 >= keys || moment <= before ||
        sampler->interpolation == cgltf_interpolation_type_step) {
        return;
    }
    cgltf_accessor_read_float(sampler->input, low + 1, &after, 1);
    float span = after - before, part = span > 0 ? (float)((moment - before) / span) : 1.0f;
    float *next = malloc(size * 3 * sizeof *next), *leaving = next + size, *coming = leaving + size;
    graphics_key_read(sampler, low + 1, 0, size, next);
    if (sampler->interpolation == cgltf_interpolation_type_cubic_spline) {
        graphics_key_read(sampler, low, 1, size, leaving);
        graphics_key_read(sampler, low + 1, -1, size, coming);
        float two = part * part, three = two * part;
        for (size_t at = 0; at < size; at++) {
            into[at] = (2 * three - 3 * two + 1) * into[at] +
                       span * (three - 2 * two + part) * leaving[at] +
                       (3 * two - 2 * three) * next[at] + span * (three - two) * coming[at];
        }
    } else {
        float one = 1.0f - part, other = part;
        if (turns) {
            // The shorter way round, at an even speed.
            float along = into[0] * next[0] + into[1] * next[1] + into[2] * next[2] +
                          into[3] * next[3];
            float sign = along < 0 ? -1.0f : 1.0f;
            along *= sign;
            if (along < 0.9995f) {
                float angle = acosf(along), sine = sinf(angle);
                one = sinf((1.0f - part) * angle) / sine;
                other = sinf(part * angle) / sine;
            }
            other *= sign;
        }
        for (size_t at = 0; at < size; at++) {
            into[at] = into[at] * one + next[at] * other;
        }
    }
    free(next);
}

// How long an animation takes: its last key.
static double graphics_animation_length(const cgltf_animation *animation) {
    double longest = 0;
    for (cgltf_size at = 0; at < animation->samplers_count; at++) {
        const cgltf_accessor *input = animation->samplers[at].input;
        float time = 0;
        if (input->count > 0 && cgltf_accessor_read_float(input, input->count - 1, &time, 1)) {
            longest = fmax(longest, time);
        }
    }
    return longest;
}

// Moves a model to `seconds` of its animation called `name` (the first for
// an empty name), started again and again when it `loops`; to how it stands
// at rest without such an animation, or for `seconds` below 0.
static void graphics_model_move(GraphicsModel *model, const char *name, double seconds,
                                bool loops) {
    cgltf_data *data = model->data;
    if (data == NULL) {
        return;
    }
    int64_t chosen = -1;
    for (cgltf_size at = 0; seconds >= 0 && chosen < 0 && at < data->animations_count; at++) {
        const char *own = data->animations[at].name;
        if (name[0] == '\0' || (own != NULL && strcmp(own, name) == 0)) {
            chosen = (int64_t)at;
        }
    }
    const cgltf_animation *animation = chosen >= 0 ? &data->animations[chosen] : NULL;
    double moment = -1;
    if (animation != NULL) {
        double length = graphics_animation_length(animation);
        moment = length <= 0 ? 0 : loops ? fmod(seconds, length) : fmin(seconds, length);
    }
    if (model->animation == chosen && model->moment == moment) {
        return;
    }
    model->animation = chosen;
    model->moment = moment;
    for (cgltf_size at = 0; at < data->nodes_count; at++) {
        cgltf_node *node = &data->nodes[at];
        const cgltf_node *rest = &model->rest[at];
        memcpy(node->translation, rest->translation, sizeof node->translation);
        memcpy(node->rotation, rest->rotation, sizeof node->rotation);
        memcpy(node->scale, rest->scale, sizeof node->scale);
        if (node->weights_count > 0) {
            memcpy(node->weights, model->rest_weights[at],
                   node->weights_count * sizeof *node->weights);
        }
    }
    for (cgltf_size at = 0; animation != NULL && at < animation->channels_count; at++) {
        const cgltf_animation_channel *channel = &animation->channels[at];
        cgltf_node *node = channel->target_node;
        if (node == NULL) {
            continue;
        }
        switch (channel->target_path) {
        case cgltf_animation_path_type_translation:
            graphics_sampled(channel->sampler, moment, 3, false, node->translation);
            break;
        case cgltf_animation_path_type_scale:
            graphics_sampled(channel->sampler, moment, 3, false, node->scale);
            break;
        case cgltf_animation_path_type_rotation: {
            graphics_sampled(channel->sampler, moment, 4, true, node->rotation);
            float length = sqrtf(node->rotation[0] * node->rotation[0] +
                                 node->rotation[1] * node->rotation[1] +
                                 node->rotation[2] * node->rotation[2] +
                                 node->rotation[3] * node->rotation[3]);
            for (int each = 0; length > 0 && each < 4; each++) {
                node->rotation[each] /= length;
            }
            break;
        }
        case cgltf_animation_path_type_weights:
            if (node->weights_count > 0) {
                graphics_sampled(channel->sampler, moment, node->weights_count, false,
                                 node->weights);
            }
            break;
        default:
            break;
        }
    }
    graphics_model_places(model, data);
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
    bool moves = problem == NULL && data->animations_count > 0;
    if (moves) {
        // Shares of shapes that are the mesh's own, for its node to change.
        for (cgltf_size at = 0; at < data->nodes_count; at++) {
            cgltf_node *node = &data->nodes[at];
            if (node->mesh != NULL && node->weights_count == 0 && node->mesh->primitives_count > 0 &&
                node->mesh->primitives[0].targets_count > 0) {
                size_t shapes = node->mesh->primitives[0].targets_count;
                node->weights = calloc(shapes, sizeof *node->weights);
                node->weights_count = shapes;
                for (size_t each = 0; each < shapes && each < node->mesh->weights_count; each++) {
                    node->weights[each] = node->mesh->weights[each];
                }
            }
        }
        model->data = data;
        model->animation = -1;
        model->moment = -1;
        model->rest = malloc((data->nodes_count + 1) * sizeof *model->rest);
        model->rest_weights = calloc(data->nodes_count + 1, sizeof *model->rest_weights);
        for (cgltf_size at = 0; at < data->nodes_count; at++) {
            const cgltf_node *node = &data->nodes[at];
            model->rest[at] = *node;
            if (node->weights_count > 0) {
                size_t size = node->weights_count * sizeof *node->weights;
                model->rest_weights[at] = malloc(size);
                memcpy(model->rest_weights[at], node->weights, size);
            }
        }
    }
    if (problem == NULL) {
        graphics_model_places(model, data);
    }
    for (size_t at = 0; problem == NULL && at < model->part_count; at++) {
        GraphicsModelPart *part = &model->parts[at];
        const cgltf_skin *skin = part->joints != NULL ? part->node->skin : NULL;
        if (skin != NULL) {
            part->bound = calloc(skin->joints_count + 1, 16 * sizeof *part->bound);
            for (cgltf_size joint = 0; joint < skin->joints_count; joint++) {
                float *bound = part->bound + 16 * joint;
                bound[0] = bound[5] = bound[10] = bound[15] = 1;
                if (skin->inverse_bind_matrices != NULL) {
                    cgltf_accessor_read_float(skin->inverse_bind_matrices, joint, bound, 16);
                }
            }
        }
        if (moves) {
            if (skin != NULL && part->shape_count == 0 && !part->flat) {
                graphics_model_skin(part);
            }
            continue;
        }
        // It stays as it is: its corners as they stand are all it needs.
        GraphicsShape made = {0};
        graphics_model_pose(model, data, part, false, &made);
        free(part->vertices);
        free(part->shapes);
        free(part->weights);
        free(part->taken);
        free(part->joints);
        free(part->bound);
        part->vertices = made.corners;
        part->vertex_count = made.count;
        part->taken = made.indices;
        part->taken_count = made.index_count;
        part->shapes = part->weights = part->bound = NULL;
        part->joints = NULL;
        part->node = NULL;
    }
    if (data != NULL && !moves) {
        cgltf_free(data);
        free(model->places);
        model->places = NULL;
    }
    if (problem != NULL) {
        fprintf(stderr, "graphics: a model is %s\n", problem);
        return false;
    }
    return true;
}

// The frame's file at `index` (a number of the draw list) as a model, read
// the first time; NULL when it cannot be read.
static GraphicsModel *graphics_frame_model(double index) {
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

// The model whose part `graphics_shape_model` makes.
static const GraphicsModel *graphics_posed_model;

static void graphics_shape_model(GraphicsShape *shape, const double *numbers) {
    const GraphicsModelPart *part;
    memcpy(&part, numbers, sizeof part);
    if (part->node != NULL) {
        const GraphicsModel *model = graphics_posed_model;
        graphics_model_pose(model, model->data, part, numbers[1] != 0.0, shape);
        return;
    }
    // Made when it was read.
    graphics_corner_room(&shape->corners, &shape->capacity, 0, part->vertex_count + 1,
                         GRAPHICS_CORNER_FLOATS);
    graphics_index_room(&shape->indices, &shape->index_capacity, 0, part->taken_count + 1);
    memcpy(shape->corners, part->vertices,
           part->vertex_count * GRAPHICS_CORNER_FLOATS * sizeof(float));
    memcpy(shape->indices, part->taken, part->taken_count * sizeof *part->taken);
    shape->count = part->vertex_count;
    shape->index_count = part->taken_count;
}

// Draws a part of a model as it is now, at `matrix`.
static void graphics_model_part(GraphicsScene3 *scene, const double matrix[16],
                                const GraphicsMaterial *material, const GraphicsModel *model,
                                GraphicsModelPart *part) {
    static const double whole[3] = {1, 1, 1};
    double numbers[4] = {0, 1, 0, 0};
    memcpy(numbers, &part, sizeof part);
    if (part->node == NULL) {
        graphics_draw_shape(scene, matrix, material,
                            graphics_shape(scene, GRAPHICS_SHAPE_MODEL, numbers, 2, 0), whole);
        return;
    }
    graphics_posed_model = model;
    if (part->skin.kept && !scene->frame->picking) {
        graphics_model_joints(scene->frame, model, part);
        size_t before = scene->frame->placed_count;
        graphics_draw_shape(scene, matrix, material, &part->skin, whole);
        if (scene->frame->placed_count > before) {
            scene->frame->placed[before * GRAPHICS_COPY_FLOATS + 27] = (float)part->first_joint;
        }
        return;
    }
    if (part->joints == NULL && part->shape_count == 0) {
        // Moved as a whole by its node, when that turns, moves and scales it
        // every way alike.
        const float *place = model->places + 16 * (part->node - model->data->nodes);
        double cofactor[9], node[16], lengths[3];
        bool even = graphics_model_cofactor(place, cofactor) > 0;
        for (int at = 0; at < 16; at++) {
            node[at] = place[at];
        }
        for (int column = 0; column < 3; column++) {
            const double *one = node + 4 * column, *two = node + 4 * ((column + 1) % 3);
            lengths[column] = sqrt(one[0] * one[0] + one[1] * one[1] + one[2] * one[2]);
            double lean = one[0] * two[0] + one[1] * two[1] + one[2] * two[2];
            even = even && lengths[column] > 0 &&
                   fabs(lengths[column] - lengths[0]) <= 1e-4 * lengths[0] &&
                   fabs(lean) <= 1e-4 * lengths[0] * lengths[0];
        }
        if (even) {
            double both[16];
            graphics_multiply(matrix, node, both);
            graphics_draw_shape(scene, both, material,
                                graphics_shape(scene, GRAPHICS_SHAPE_MODEL, numbers, 2, 0), whole);
            return;
        }
    }
    numbers[1] = 0;
    numbers[2] = (double)model->animation;
    numbers[3] = model->moment;
    graphics_draw_shape(scene, matrix, material,
                        graphics_shape(scene, GRAPHICS_SHAPE_MODEL, numbers, 4, 0), whole);
}

// A model's triangles, through `matrix` and the camera, their colors
// multiplied by `tint`.
static void graphics_model(GraphicsScene3 *scene, const double matrix[16], const double tint[4],
                           const GraphicsModel *model) {
    for (size_t index = 0; index < model->part_count; index++) {
        GraphicsModelPart *part = &model->parts[index];
        GraphicsMaterial material = {
            .specular = part->specular,
            .shininess = part->shininess,
            .emissive = part->emissive,
            .smooth = true,
            .casts = true,
        };
        for (int at = 0; at < 4; at++) {
            material.color[at] = part->color[at] * tint[at];
        }
        if ((part->texture != NULL || part->bumps != NULL) && !graphics_no_images) {
            const GraphicsImage *image =
                part->bumps != NULL
                    ? graphics_atlas_bumped(part->texture, part->bumps, part->bumps_scale)
                    : graphics_atlas_image(part->texture);
            material.image = image->width > 0 ? image : NULL;
        }
        size_t first = scene->frame->vertex_count;
        graphics_model_part(scene, matrix, &material, model, part);
        graphics_solid_done(scene, first, &material, matrix + 12);
    }
}

// ----- Text ------------------------------------------------------------------------

// Glyphs are drawn from signed distance fields: each glyph is rasterized
// once, at GRAPHICS_GLYPH_EM pixels to the em, as distances to its edge
// (128 on the edge, falling by GRAPHICS_GLYPH_SPREAD per pixel outside),
// into the atlas; the shader turns distances into a sharp, smoothed edge at
// any size. Layout is left to right, by the font's advances and its `kern`
// table, lines broken at "\n" and, given a width, between words.
#define GRAPHICS_GLYPH_EM 48.0
#define GRAPHICS_GLYPH_PADDING 6
#define GRAPHICS_GLYPH_SPREAD (128.0 / GRAPHICS_GLYPH_PADDING)

// A font read once and kept, known by its bytes (the default font has none).
#define GRAPHICS_KNOWN_CHARACTERS 0x250

typedef struct GraphicsFont {
    const String *bytes;  // NULL for the default font
    int64_t length;
    uint64_t sample;
    bool ok;
    stbtt_fontinfo info;
    double units_per_em, ascent, descent;  // in font units
    // The glyphs of the first characters (most text's), found once: one more
    // than the glyph, 0 when not looked for yet.
    int32_t glyphs[GRAPHICS_KNOWN_CHARACTERS];
    // Where its tables for text.c are (0 for none): GSUB, GPOS, the classes
    // of GDEF, CBLC and CBDT, COLR and CPAL; and whether letters that are
    // not joined by their script may change beside others.
    uint32_t substitutions, positions, glyph_classes, bitmap_places, bitmaps, layers, palettes;
    bool ligates;
} GraphicsFont;

// Reads a font whose glyphs may only be pictures, and where its tables for
// text.c are; false for a file that is not a font it can read.
static bool text_font_read(GraphicsFont *font, const unsigned char *data, int offset);

// Whether a glyph's outline is all inside the font's file: stb_truetype reads
// as far as the glyph says it goes (CVE-2026-18497).
static bool text_glyph_fits(const GraphicsFont *font, int32_t glyph, int depth);

static struct {
    GraphicsFont **fonts;  // fonts[0] is the default font
    size_t count;
    size_t capacity;
} graphics_fonts;

static GraphicsFont *graphics_font_add(const String *bytes, const unsigned char *data,
                                       int64_t length) {
    if (graphics_fonts.count == graphics_fonts.capacity) {
        graphics_fonts.capacity = graphics_fonts.capacity == 0 ? 4 : graphics_fonts.capacity * 2;
        graphics_fonts.fonts = realloc(graphics_fonts.fonts,
                                       graphics_fonts.capacity * sizeof *graphics_fonts.fonts);
    }
    GraphicsFont *font = calloc(1, sizeof *font);
    font->bytes = bytes;
    font->length = length;
    font->sample = bytes != NULL ? graphics_sample(bytes) : 0;
    if (bytes != NULL) {
        destrier_retain((void *)bytes);
    }
    int offset = length > 0 && length < INT32_MAX ? stbtt_GetFontOffsetForIndex(data, 0) : -1;
    if (offset >= 0 && text_font_read(font, data, offset)) {
        int ascent = 0, descent = 0, gap = 0;
        stbtt_GetFontVMetrics(&font->info, &ascent, &descent, &gap);
        double scale = stbtt_ScaleForMappingEmToPixels(&font->info, 1.0f);
        font->units_per_em = scale > 0 ? 1.0 / scale : 1000.0;
        font->ascent = ascent;
        font->descent = descent;
        font->ok = true;
    } else {
        fprintf(stderr, "graphics: a font is not a TrueType or OpenType file it can read\n");
    }
    graphics_fonts.fonts[graphics_fonts.count++] = font;
    return font;
}

// The font `bytes` (NULL or empty for the default font), read the first
// time; its number in `*index`.
static GraphicsFont *graphics_font(const String *bytes, int32_t *index) {
    if (graphics_fonts.count == 0) {
        graphics_font_add(NULL, graphics_default_font, (int64_t)sizeof graphics_default_font);
    }
    if (bytes == NULL || bytes->length == 0) {
        *index = 0;
        return graphics_fonts.fonts[0];
    }
    uint64_t sample = graphics_sample(bytes);
    for (size_t at = 1; at < graphics_fonts.count; at++) {
        GraphicsFont *font = graphics_fonts.fonts[at];
        if (font->bytes != NULL && font->length == bytes->length && font->sample == sample &&
            (font->bytes == bytes ||
             memcmp(font->bytes->bytes, bytes->bytes, (size_t)bytes->length) == 0)) {
            *index = (int32_t)at;
            return font->ok ? font : graphics_fonts.fonts[0];
        }
    }
    *index = (int32_t)graphics_fonts.count;
    GraphicsFont *font =
        graphics_font_add(bytes, (const unsigned char *)bytes->bytes, bytes->length);
    return font->ok ? font : graphics_fonts.fonts[0];
}

// The frame's font at `index` (a number of the draw list; -1 for the
// default font).
static GraphicsFont *graphics_frame_font(double index, int32_t *number) {
    if (graphics_images_list == NULL || index < 0 ||
        index >= (double)graphics_images_list->length) {
        return graphics_font(NULL, number);
    }
    return graphics_font(((String **)graphics_images_list->data)[(int64_t)index], number);
}

// A glyph in the atlas: where, and how its box sits on the pen (in pixels
// at GRAPHICS_GLYPH_EM, y down from the baseline). Kept in a hash table by
// font and glyph; placed again when the atlas started over.
typedef struct GraphicsGlyph {
    int32_t font, glyph;  // font -1: an empty slot
    int32_t generation;
    int32_t x, y, width, height, layer;
    double left, top;
    // An image, not a distance field: 1 to be colored as the text, 2 in its
    // own colors.
    int32_t image;
} GraphicsGlyph;

static struct {
    GraphicsGlyph *slots;
    size_t capacity;  // a power of two
    size_t count;
} graphics_glyphs;

static GraphicsGlyph *graphics_glyph_slot(int32_t font, int32_t glyph) {
    if (graphics_glyphs.count * 2 >= graphics_glyphs.capacity) {
        GraphicsGlyph *old = graphics_glyphs.slots;
        size_t old_capacity = graphics_glyphs.capacity;
        graphics_glyphs.capacity = old_capacity == 0 ? 512 : old_capacity * 2;
        graphics_glyphs.slots = malloc(graphics_glyphs.capacity * sizeof *graphics_glyphs.slots);
        for (size_t at = 0; at < graphics_glyphs.capacity; at++) {
            graphics_glyphs.slots[at].font = -1;
        }
        graphics_glyphs.count = 0;
        for (size_t at = 0; at < old_capacity; at++) {
            if (old[at].font >= 0) {
                *graphics_glyph_slot(old[at].font, old[at].glyph) = old[at];
                graphics_glyphs.count++;
            }
        }
        free(old);
    }
    size_t mask = graphics_glyphs.capacity - 1;
    size_t at = ((uint32_t)font * 2654435761u ^ (uint32_t)glyph * 40503u) & mask;
    while (graphics_glyphs.slots[at].font >= 0 &&
           (graphics_glyphs.slots[at].font != font || graphics_glyphs.slots[at].glyph != glyph)) {
        at = (at + 1) & mask;
    }
    return &graphics_glyphs.slots[at];
}

// The glyph `glyph` of the font numbered `number` in the atlas, its field
// made the first time; NULL when it shows nothing (a space).
static const GraphicsGlyph *graphics_glyph(GraphicsFont *font, int32_t number, int32_t glyph) {
    GraphicsGlyph *slot = graphics_glyph_slot(number, glyph);
    if (slot->font >= 0 && slot->generation == graphics_atlas.generation) {
        return slot->width > 0 ? slot : NULL;
    }
    if (slot->font < 0) {
        graphics_glyphs.count++;
    }
    *slot = (GraphicsGlyph){.font = number, .glyph = glyph, .generation = graphics_atlas.generation};
    if (!text_glyph_fits(font, glyph, 0)) {
        return NULL;
    }
    float scale = stbtt_ScaleForMappingEmToPixels(&font->info, (float)GRAPHICS_GLYPH_EM);
    int width = 0, height = 0, left = 0, top = 0;
    unsigned char *field =
        stbtt_GetGlyphSDF(&font->info, scale, glyph, GRAPHICS_GLYPH_PADDING, 128,
                          (float)GRAPHICS_GLYPH_SPREAD, &width, &height, &left, &top);
    if (field == NULL || width <= 0 || height <= 0) {
        stbtt_FreeSDF(field, NULL);
        return NULL;
    }
    int32_t x = 0, y = 0, layer = 0;
    if (!graphics_atlas_place(width, height, &x, &y, &layer)) {
        stbtt_FreeSDF(field, NULL);
        return NULL;
    }
    // (It may have started over.)
    slot->generation = graphics_atlas.generation;
    unsigned char *pixels = malloc((size_t)width * height * 4);
    for (int at = 0; at < width * height; at++) {
        pixels[at * 4] = pixels[at * 4 + 1] = pixels[at * 4 + 2] = 255;
        pixels[at * 4 + 3] = field[at];
    }
    graphics_atlas_copy(pixels, width, height, x, y, layer);
    free(pixels);
    stbtt_FreeSDF(field, NULL);
    slot->x = x;
    slot->y = y;
    slot->layer = layer;
    slot->width = width;
    slot->height = height;
    slot->left = left;
    slot->top = top;
    return slot;
}

// How much of a pixel a crisp glyph must cover to fill it (of 255): under
// half, so that strokes thinner than a pixel, in a font not made for its
// size, still show.
#define GRAPHICS_CRISP_CUT 64

// The glyph `glyph` of the font numbered `number` for crisp text, drawn at
// `pixels` pixels to the em without smoothing (each pixel of it fully
// covered or not at all), white with the coverage as alpha; its box in
// whole pixels from the pen. Kept beside the distance fields, under a key
// of its own for each size. NULL when it shows nothing.
static const GraphicsGlyph *graphics_crisp_glyph(GraphicsFont *font, int32_t number,
                                                 int32_t glyph, int32_t pixels_to_em) {
    // Fonts are numbered from 0, sizes kept below 2^18: the key stays
    // positive and apart from a distance field's (its number alone).
    int32_t key = number + 4096 * (pixels_to_em < 262143 ? pixels_to_em : 262143) + 4096;
    GraphicsGlyph *slot = graphics_glyph_slot(key, glyph);
    if (slot->font >= 0 && slot->generation == graphics_atlas.generation) {
        return slot->width > 0 ? slot : NULL;
    }
    if (slot->font < 0) {
        graphics_glyphs.count++;
    }
    *slot = (GraphicsGlyph){.font = key, .glyph = glyph, .generation = graphics_atlas.generation};
    if (!text_glyph_fits(font, glyph, 0)) {
        return NULL;
    }
    float scale = stbtt_ScaleForMappingEmToPixels(&font->info, (float)pixels_to_em);
    int left = 0, top = 0, right = 0, bottom = 0;
    stbtt_GetGlyphBitmapBox(&font->info, glyph, scale, scale, &left, &top, &right, &bottom);
    int width = right - left, height = bottom - top;
    if (width <= 0 || height <= 0) {
        return NULL;
    }
    unsigned char *coverage = malloc((size_t)width * height);
    stbtt_MakeGlyphBitmap(&font->info, coverage, width, height, width, scale, scale, glyph);
    int32_t x = 0, y = 0, layer = 0;
    if (!graphics_atlas_place(width, height, &x, &y, &layer)) {
        free(coverage);
        return NULL;
    }
    // (It may have started over.)
    slot->generation = graphics_atlas.generation;
    unsigned char *pixels = malloc((size_t)width * height * 4);
    for (int at = 0; at < width * height; at++) {
        pixels[at * 4] = pixels[at * 4 + 1] = pixels[at * 4 + 2] = 255;
        pixels[at * 4 + 3] = coverage[at] >= GRAPHICS_CRISP_CUT ? 255 : 0;
    }
    graphics_atlas_copy(pixels, width, height, x, y, layer);
    free(pixels);
    free(coverage);
    slot->x = x;
    slot->y = y;
    slot->layer = layer;
    slot->width = width;
    slot->height = height;
    slot->left = left;
    slot->top = top;
    return slot;
}

// The next character of UTF-8 `text` at `*at` (moved past it); U+FFFD for
// a malformed byte.
static int32_t graphics_next_character(const char *text, int64_t length, int64_t *at) {
    const unsigned char *bytes = (const unsigned char *)text;
    unsigned char first = bytes[*at];
    int extra = first < 0x80                ? 0
                : (first & 0xE0) == 0xC0 ? 1
                : (first & 0xF0) == 0xE0 ? 2
                : (first & 0xF8) == 0xF0 ? 3
                                         : -1;
    if (extra <= 0 || *at + extra >= length) {
        (*at)++;
        return extra == 0 ? first : 0xFFFD;
    }
    int32_t value = first & (0x3F >> extra);
    for (int index = 1; index <= extra; index++) {
        unsigned char next = bytes[*at + index];
        if ((next & 0xC0) != 0x80) {
            (*at)++;
            return 0xFFFD;
        }
        value = value << 6 | (next & 0x3F);
    }
    *at += 1 + extra;
    return value;
}

// How far `glyph` moves the pen after the glyph `before` (0 for none), in
// font units, kerning included; for crisp text (`crisp`, its pixels per
// font unit, above 0), rounded to whole pixels.
static int32_t graphics_glyph_of(GraphicsFont *font, int32_t character) {
    if (character < 0 || character >= GRAPHICS_KNOWN_CHARACTERS) {
        return stbtt_FindGlyphIndex(&font->info, character);
    }
    if (font->glyphs[character] == 0) {
        font->glyphs[character] = stbtt_FindGlyphIndex(&font->info, character) + 1;
    }
    return font->glyphs[character] - 1;
}

static double graphics_advance(GraphicsFont *font, int32_t before, int32_t glyph, double crisp) {
    int advance = 0, bearing = 0;
    stbtt_GetGlyphHMetrics(&font->info, glyph, &advance, &bearing);
    double kern = before > 0 ? stbtt_GetGlyphKernAdvance(&font->info, before, glyph) : 0;
    if (crisp > 0) {
        return round((advance + kern) * crisp) / crisp;
    }
    return advance + kern;
}

// The width of text[start, end) in font units, trailing spaces left out.
static double graphics_run_width(GraphicsFont *font, const char *text, int64_t start,
                                 int64_t end, double spacing, double crisp) {
    while (end > start && text[end - 1] == ' ') {
        end--;
    }
    double width = 0;
    int32_t before = 0;
    for (int64_t at = start; at < end;) {
        int32_t glyph = graphics_glyph_of(font, graphics_next_character(text, end, &at));
        width += graphics_advance(font, before, glyph, crisp) + spacing;
        before = glyph;
    }
    return width;
}

// A line of laid out text: its bytes and width (font units).
typedef struct GraphicsLine {
    int64_t start, end;
    double width;
} GraphicsLine;

// Cuts `text` into lines, at "\n" and, when `wrap` (font units) is above 0,
// after the last space that keeps a line within it (or, for a word wider
// than a line, before the character that does not fit), with `spacing`
// (font units) after each letter, advances rounded to whole pixels for
// crisp text (`crisp` pixels per font unit, 0 for none). The lines go in
// `*lines` (to free); gives their number.
static size_t graphics_layout(GraphicsFont *font, const char *text, int64_t length, double wrap,
                              double spacing, double crisp, GraphicsLine **lines) {
    size_t count = 0, capacity = 4;
    *lines = malloc(capacity * sizeof **lines);
#define GRAPHICS_LINE_ADD(from, to)                                                    \
    do {                                                                               \
        if (count == capacity) {                                                       \
            capacity *= 2;                                                             \
            *lines = realloc(*lines, capacity * sizeof **lines);                       \
        }                                                                              \
        (*lines)[count++] = (GraphicsLine){(from), (to),                               \
                                           graphics_run_width(font, text, (from), (to), spacing, crisp)}; \
    } while (0)
    int64_t start = 0;
    while (true) {
        int64_t end = start;
        while (end < length && text[end] != '\n') {
            end++;
        }
        // The paragraph text[start, end), wrapped.
        int64_t line = start;
        while (true) {
            if (wrap <= 0) {
                GRAPHICS_LINE_ADD(line, end);
                break;
            }
            double width = 0;
            int32_t before = 0;
            int64_t at = line, space = -1, cut = end;
            while (at < end) {
                int64_t here = at;
                int32_t character = graphics_next_character(text, end, &at);
                int32_t glyph = graphics_glyph_of(font, character);
                width += graphics_advance(font, before, glyph, crisp) + spacing;
                before = glyph;
                if (character == ' ') {
                    space = at;
                } else if (width > wrap && here > line) {
                    cut = space > line ? space : here;
                    break;
                }
            }
            GRAPHICS_LINE_ADD(line, cut);
            if (cut >= end) {
                break;
            }
            line = cut;
            while (line < end && text[line] == ' ') {
                line++;
            }
            if (line >= end) {
                break;
            }
        }
        if (end >= length) {
            break;
        }
        start = end + 1;
    }
#undef GRAPHICS_LINE_ADD
    return count;
}

// Text as the draw list gives it: its font, size (pixels or metres to the
// em), width to wrap at (-1 for none), alignment (0 left, 1 center, 2
// right), line height (times the size) and the room after each letter (in
// the units of its size). Crisp text is set at a whole size, its glyphs
// drawn without smoothing at that size, each on whole pixels.
typedef struct GraphicsText {
    GraphicsFont *font;
    int32_t font_number;
    double size, wrap, align, line_height, spacing;
    const char *text;
    int64_t length;
    bool crisp;
} GraphicsText;

// Calls `glyph_at` for each glyph of `text`, with its box (left, top,
// width, height) in the text's own space (from its top left corner, y
// down, in the units of its size), then its line's baseline (y); gives the
// text's width and height.
typedef void (*GraphicsGlyphAt)(void *context, const GraphicsGlyph *glyph, const double box[5]);

#include "text.c"

static void graphics_text_walk(const GraphicsText *given, GraphicsGlyphAt glyph_at, void *context,
                               double *width, double *height) {
    GraphicsText crisp_text = *given;
    if (given->crisp) {
        crisp_text.size = fmax(round(given->size), 1.0);
        crisp_text.spacing = round(given->spacing);
    }
    const GraphicsText *text = given->crisp ? &crisp_text : given;
    if (!graphics_text_is_plain(text)) {
        graphics_text_shaped(text, glyph_at, context, width, height, 0, NULL);
        return;
    }
    GraphicsFont *font = text->font;
    double unit = text->size / font->units_per_em;
    double crisp = text->crisp ? unit : 0.0;
    GraphicsLine *lines = NULL;
    size_t count = graphics_layout(font, text->text, text->length,
                                   text->wrap > 0 ? text->wrap / unit : 0,
                                   unit > 0 ? text->spacing / unit : 0, crisp, &lines);
    double widest = 0;
    for (size_t index = 0; index < count; index++) {
        if (lines[index].width * unit > widest) {
            widest = lines[index].width * unit;
        }
    }
    double box = text->wrap > 0 ? text->wrap : widest;
    double line_height = text->size * text->line_height;
    if (text->crisp) {
        line_height = fmax(round(line_height), 1.0);
    }
    *width = widest;
    *height = line_height * (double)count;
    if (glyph_at != NULL) {
        double glyph_unit = text->size / GRAPHICS_GLYPH_EM;
        // The baseline in a line's box: the font's ascent and descent
        // centered in it.
        double baseline = (line_height - (font->ascent - font->descent) * unit) / 2.0 +
                          font->ascent * unit;
        for (size_t index = 0; index < count; index++) {
            const GraphicsLine *line = &lines[index];
            double pen = text->align == 1 ? (box - line->width * unit) / 2.0
                       : text->align == 2 ? box - line->width * unit
                                          : 0.0;
            double y = line_height * (double)index + baseline;
            if (text->crisp) {
                pen = floor(pen);
                y = round(y);
            }
            int32_t before = 0;
            for (int64_t at = line->start; at < line->end;) {
                int32_t glyph = graphics_glyph_of(
                    font, graphics_next_character(text->text, line->end, &at));
                if (text->crisp) {
                    const GraphicsGlyph *placed =
                        graphics_no_images ? NULL
                                           : graphics_crisp_glyph(font, text->font_number, glyph,
                                                                  (int32_t)text->size);
                    if (placed != NULL) {
                        double box_at[5] = {pen + placed->left, y + placed->top, placed->width,
                                            placed->height, y};
                        glyph_at(context, placed, box_at);
                    }
                    pen += graphics_advance(font, before, glyph, crisp) * unit + text->spacing;
                    before = glyph;
                    continue;
                }
                int advance = 0, bearing = 0;
                stbtt_GetGlyphHMetrics(&font->info, glyph, &advance, &bearing);
                if (before > 0) {
                    pen += stbtt_GetGlyphKernAdvance(&font->info, before, glyph) * unit;
                }
                const GraphicsGlyph *placed =
                    graphics_no_images ? NULL : graphics_glyph(font, text->font_number, glyph);
                if (placed != NULL) {
                    double box_at[5] = {pen + placed->left * glyph_unit,
                                        y + placed->top * glyph_unit, placed->width * glyph_unit,
                                        placed->height * glyph_unit, y};
                    glyph_at(context, placed, box_at);
                }
                pen += advance * unit + text->spacing;
                before = glyph;
            }
        }
    }
    free(lines);
}

static GraphicsText graphics_text_read(const double *values, int64_t count,
                                       const double *bytes, char **kept) {
    GraphicsText text = {
        .size = values[1] > 0 ? values[1] : 0.0,
        .wrap = values[2],
        .align = values[3],
        .line_height = values[4],
        .length = count,
    };
    text.font = graphics_frame_font(values[0], &text.font_number);
    char *characters = malloc((size_t)count + 1);
    for (int64_t index = 0; index < count; index++) {
        characters[index] = (char)(int)bytes[index];
    }
    characters[count] = '\0';
    text.text = characters;
    *kept = characters;
    return text;
}

// A glyph's corners: x y u v, clockwise from the top left (y down).
static void graphics_glyph_corners(const GraphicsGlyph *glyph, const double box[4],
                                   double corners[4][4]) {
    double u0 = (double)glyph->x / GRAPHICS_ATLAS, v0 = (double)glyph->y / GRAPHICS_ATLAS;
    double u1 = (double)(glyph->x + glyph->width) / GRAPHICS_ATLAS;
    double v1 = (double)(glyph->y + glyph->height) / GRAPHICS_ATLAS;
    double x = box[0], y = box[1], w = box[2], h = box[3];
    double made[4][4] = {{x, y, u0, v0}, {x + w, y, u1, v0}, {x + w, y + h, u1, v1},
                         {x, y + h, u0, v1}};
    memcpy(corners, made, sizeof made);
}

typedef struct GraphicsText2D {
    GraphicsFrame *frame;
    const double *transform;
    const double *color;
    double x, y, width, height;
    // Leaning to the right: x moves by this much of the height above the
    // baseline.
    double slant;
    // Crisp: each glyph an image drawn pixelated, on whole pixels.
    bool crisp;
} GraphicsText2D;

static void graphics_glyph_2d(void *context, const GraphicsGlyph *glyph, const double box[5]) {
    GraphicsText2D *at = context;
    // The glyph's box and baseline in the item's space.
    double placed[5] = {at->x + box[0], at->y + box[1], box[2], box[3], at->y + box[4]};
    if (at->crisp) {
        graphics_snap(at->transform, &placed[0], &placed[1], &placed[2], &placed[3]);
    }
    const double about[4] = {(double)glyph->x / GRAPHICS_ATLAS, (double)glyph->y / GRAPHICS_ATLAS,
                             (double)(glyph->x + glyph->width) / GRAPHICS_ATLAS,
                             (double)(glyph->y + glyph->height) / GRAPHICS_ATLAS};
    const double own[4] = {1.0, 1.0, 1.0, at->color[3]};
    // It leans from its baseline.
    placed[0] += at->slant * (placed[4] - placed[1] - placed[3]);
    graphics_box_2d(at->frame, at->transform, placed, at->slant,
                    glyph->image == 2 ? own : at->color,
                    (at->crisp ? 3.0 : glyph->image != 0 ? 1.0 : 2.0) +
                        GRAPHICS_LAYER * glyph->layer,
                    about, 0.0, at->width, at->height);
}

typedef struct GraphicsText3D {
    GraphicsFrame *frame;
    const GraphicsCamera *camera;
    double center[3];
    const double *color;
    double box_width, box_height;
    // Crisp: the center in clip space, and the box's top left corner and
    // the surface's size, in its pixels.
    double clip[4];
    double left, top, surface_width, surface_height;
} GraphicsText3D;

// A glyph of a 3D label: facing the eye, the label's box centered on its
// point.
static void graphics_glyph_3d(void *context, const GraphicsGlyph *glyph, const double box[5]) {
    GraphicsText3D *at = context;
    double corners[4][4];
    graphics_glyph_corners(glyph, box, corners);
    // Counterclockwise as the eye sees it (y up).
    static const int order[6] = {0, 2, 1, 0, 3, 2};
    for (int index = 0; index < 6; index++) {
        const double *corner = corners[order[index]];
        double across = corner[0] - at->box_width / 2.0;
        double up = at->box_height / 2.0 - corner[1];
        GraphicsVertex vertex = {
            .color = {glyph->image == 2 ? 1.0 : at->color[0], glyph->image == 2 ? 1.0 : at->color[1],
                      glyph->image == 2 ? 1.0 : at->color[2], at->color[3]},
            .u = corner[2],
            .v = corner[3],
            .textured = (glyph->image != 0 ? 1.0 : 2.0) + GRAPHICS_LAYER * glyph->layer,
            .emissive = 1.0,
            .shininess = 1.0,
        };
        double world[4] = {0, 0, 0, 1};
        for (int axis = 0; axis < 3; axis++) {
            world[axis] = at->center[axis] + at->camera->side[axis] * across +
                          at->camera->upward[axis] * up;
            vertex.world[axis] = world[axis];
        }
        graphics_cross(at->camera->side, at->camera->upward, vertex.normal);
        const double *matrix = at->camera->view_projection;
        for (int row = 0; row < 4; row++) {
            vertex.clip[row] = matrix[row] * world[0] + matrix[4 + row] * world[1] +
                               matrix[8 + row] * world[2] + matrix[12 + row] * world[3];
        }
        graphics_vertex(at->frame, &vertex);
    }
}

// Readies a crisp 3D label: its size becomes the pixels to the em that its
// metres cover at its center (as far from the eye as the center is), and
// its box is placed around the center on whole pixels of the surface
// (`width` by `height`). False when the center is behind the eye.
static bool graphics_crisp_label(GraphicsText3D *at, GraphicsText *text, double width,
                                 double height) {
    graphics_clip_of(at->camera, at->center, at->clip);
    if (at->clip[3] <= 1e-9) {
        return false;
    }
    double above[3];
    for (int axis = 0; axis < 3; axis++) {
        above[axis] = at->center[axis] + at->camera->upward[axis] * text->size;
    }
    double raised[4];
    graphics_clip_of(at->camera, above, raised);
    double center_y = (1.0 - at->clip[1] / at->clip[3]) / 2.0 * height;
    double raised_y = raised[3] > 1e-9 ? (1.0 - raised[1] / raised[3]) / 2.0 * height : center_y;
    text->size = fabs(center_y - raised_y);
    text->crisp = true;
    graphics_text_walk(text, NULL, NULL, &at->box_width, &at->box_height);
    double center_x = (at->clip[0] / at->clip[3] + 1.0) / 2.0 * width;
    at->left = round(center_x - at->box_width / 2.0);
    at->top = round(center_y - at->box_height / 2.0);
    at->surface_width = width;
    at->surface_height = height;
    return true;
}

// A glyph of a crisp 3D label: a pixelated image on whole pixels of the
// surface, as deep as the label's center (4: drawn as 3, its empty pixels
// left out, so that they hide nothing behind them).
static void graphics_glyph_crisp_3d(void *context, const GraphicsGlyph *glyph,
                                    const double box[5]) {
    GraphicsText3D *at = context;
    double placed[4] = {at->left + box[0], at->top + box[1], box[2], box[3]};
    double corners[4][4];
    graphics_glyph_corners(glyph, placed, corners);
    // Counterclockwise as the eye sees it (y up), as `graphics_glyph_3d`.
    static const int order[6] = {0, 2, 1, 0, 3, 2};
    double w = at->clip[3];
    for (int index = 0; index < 6; index++) {
        const double *corner = corners[order[index]];
        GraphicsVertex vertex = {
            .color = {glyph->image == 2 ? 1.0 : at->color[0], glyph->image == 2 ? 1.0 : at->color[1],
                      glyph->image == 2 ? 1.0 : at->color[2], at->color[3]},
            .u = corner[2],
            .v = corner[3],
            .textured = 4.0 + GRAPHICS_LAYER * glyph->layer,
            .emissive = 1.0,
            .shininess = 1.0,
        };
        for (int axis = 0; axis < 3; axis++) {
            vertex.world[axis] = at->center[axis];
        }
        graphics_cross(at->camera->side, at->camera->upward, vertex.normal);
        // Kept at the center's w: the same depth, and no perspective
        // across the label.
        vertex.clip[0] = (corner[0] / at->surface_width * 2.0 - 1.0) * w;
        vertex.clip[1] = (1.0 - corner[1] / at->surface_height * 2.0) * w;
        vertex.clip[2] = at->clip[2];
        vertex.clip[3] = w;
        graphics_vertex(at->frame, &vertex);
    }
}

typedef struct GraphicsMeasured {
    uint64_t hash;  // 0 for none
    double width, height;
} GraphicsMeasured;

#define GRAPHICS_MEASURED 4096

static GraphicsMeasured graphics_measured[GRAPHICS_MEASURED];

// The size of text (`graphics_measure` in Destrier): its width (`part` 0,
// a small Int) or height (1), in the units of `size`, with `font` (empty for the
// default font), wrapped at `width` when it is above 0; `part` 2 and 3 for
// the same of crisp text; 4, and 5 for crisp text, for how far from its left
// the place before its character number `width` is, in a text of one line.
double destrier_graphics_measure(String *text, String *font_bytes, double size, double width,
                                 double line_height, double spacing, int64_t part_word) {
    int64_t part = small_value(part_word);
    int32_t number = 0;
    GRAPHICS_SHARED_LOCK();
    GraphicsText text_of = {
        .font = graphics_font(font_bytes, &number),
        .font_number = number,
        .size = size > 0 ? size : 0.0,
        .wrap = width,
        .align = 0,
        .line_height = line_height,
        .spacing = spacing,
        .text = text->bytes,
        .length = text->length,
        .crisp = part == 2 || part == 3 || part == 5,
    };
    if (part >= 4) {
        text_of.wrap = -1.0;
        double ignored_width = 0, ignored_height = 0, caret = 0;
        graphics_text_shaped(&text_of, NULL, NULL, &ignored_width, &ignored_height,
                             (int64_t)width, &caret);
        GRAPHICS_SHARED_UNLOCK();
        return caret;
    }
    // The same text is measured again and again (a layout for each update of
    // a window): the last sizes are kept, by a hash of all that makes them.
    const double makes[] = {number, text_of.size, width, line_height, spacing, text_of.crisp,
                            (double)text->length};
    uint64_t hash = 1469598103934665603u;
    for (size_t index = 0; index < sizeof makes / sizeof *makes; index++) {
        uint64_t bits;
        memcpy(&bits, &makes[index], sizeof bits);
        hash = graphics_mix(hash, bits);
    }
    int64_t at = 0;
    for (; at + 8 <= text->length; at += 8) {
        uint64_t bits;
        memcpy(&bits, text->bytes + at, sizeof bits);
        hash = graphics_mix(hash, bits);
    }
    uint64_t rest = 0;
    memcpy(&rest, text->bytes + at, (size_t)(text->length - at));
    hash = graphics_mix(hash, rest) | 1;
    GraphicsMeasured *kept = &graphics_measured[(hash >> 32) % GRAPHICS_MEASURED];
    if (kept->hash != hash) {
        kept->hash = hash;
        graphics_text_walk(&text_of, NULL, NULL, &kept->width, &kept->height);
    }
    double measured = part % 2 == 0 ? kept->width : kept->height;
    GRAPHICS_SHARED_UNLOCK();
    return measured;
}

// ----- Soft shadows ----------------------------------------------------------------

// A shadow is its shape's coverage, blurred on the CPU and packed into the
// atlas as white with the coverage as alpha, then drawn as a sprite tinted
// with the shadow's color under the shape. Masks are kept by a hash of
// what made them until the atlas starts over.
typedef struct GraphicsShadowMask {
    uint64_t key;
    int32_t generation;
    int32_t x, y, width, height, layer;  // in the atlas
    double left, top, across, down;  // the mask's box, in the shape's space
} GraphicsShadowMask;

#define GRAPHICS_SHADOW_MASKS 256
#define GRAPHICS_SHADOW_SIDE 512

static GraphicsShadowMask graphics_shadow_masks[GRAPHICS_SHADOW_MASKS];
static size_t graphics_shadow_next;

static uint64_t graphics_shadow_hash(uint64_t hash, const double *values, int64_t count) {
    for (int64_t index = 0; index < count; index++) {
        // Hundredths of a pixel: the same shape drawn again finds its mask.
        int64_t rounded = (int64_t)llround(values[index] * 100.0);
        for (int byte = 0; byte < 8; byte++) {
            hash = (hash ^ (uint64_t)((rounded >> (byte * 8)) & 0xff)) * 1099511628211ull;
        }
    }
    return hash;
}

static const GraphicsShadowMask *graphics_shadow_found(uint64_t key) {
    for (size_t index = 0; index < GRAPHICS_SHADOW_MASKS; index++) {
        const GraphicsShadowMask *mask = &graphics_shadow_masks[index];
        if (mask->key == key && mask->width > 0 &&
            mask->generation == graphics_atlas.generation) {
            return mask;
        }
    }
    return NULL;
}

// The sizes of three box blurs that together blur about as a Gaussian of
// `sigma` pixels would (each box 2 radius + 1 wide).
static void graphics_shadow_boxes(double sigma, int32_t radii[3]) {
    double ideal = sqrt(12.0 * sigma * sigma / 3.0 + 1.0);
    int32_t lower = (int32_t)floor(ideal);
    if (lower % 2 == 0) {
        lower--;
    }
    int32_t upper = lower + 2;
    double wanted = (12.0 * sigma * sigma - 3.0 * lower * lower - 12.0 * lower - 9.0) /
                    (-4.0 * lower - 4.0);
    int32_t smaller = (int32_t)llround(wanted);
    for (int index = 0; index < 3; index++) {
        int32_t size = index < smaller ? lower : upper;
        radii[index] = size > 1 ? (size - 1) / 2 : 0;
    }
}

// One box blur along rows (`step` 1) or columns (`step` width) of `from`
// into `to`.
static void graphics_shadow_pass(const float *from, float *to, int32_t width, int32_t height,
                                 int32_t radius, bool rows) {
    int32_t lines = rows ? height : width, length = rows ? width : height;
    size_t step = rows ? 1 : (size_t)width;
    double scale = 1.0 / (2 * radius + 1);
    for (int32_t line = 0; line < lines; line++) {
        const float *in = from + (rows ? (size_t)line * width : (size_t)line);
        float *out = to + (rows ? (size_t)line * width : (size_t)line);
        double sum = 0;
        for (int32_t at = -radius; at <= radius; at++) {
            if (at >= 0 && at < length) {
                sum += in[(size_t)at * step];
            }
        }
        for (int32_t at = 0; at < length; at++) {
            out[(size_t)at * step] = (float)(sum * scale);
            int32_t enters = at + radius + 1, leaves = at - radius;
            if (enters < length) {
                sum += in[(size_t)enters * step];
            }
            if (leaves >= 0) {
                sum -= in[(size_t)leaves * step];
            }
        }
    }
}

// Even-odd coverage of a polygon (in mask pixels), four rows of samples a
// pixel with exact coverage along each.
static void graphics_shadow_fill(float *coverage, int32_t width, int32_t height,
                                 const double *points, int64_t count) {
    double *crossings = malloc((size_t)(count + 1) * sizeof *crossings);
    for (int32_t row = 0; row < height; row++) {
        for (int sub = 0; sub < 4; sub++) {
            double y = row + (sub + 0.5) / 4.0;
            int64_t found = 0;
            for (int64_t index = 0; index < count; index++) {
                const double *a = points + 2 * index;
                const double *b = points + 2 * ((index + 1) % count);
                if ((a[1] <= y) != (b[1] <= y)) {
                    crossings[found++] = a[0] + (y - a[1]) / (b[1] - a[1]) * (b[0] - a[0]);
                }
            }
            for (int64_t one = 1; one < found; one++) {
                double value = crossings[one];
                int64_t place = one;
                while (place > 0 && crossings[place - 1] > value) {
                    crossings[place] = crossings[place - 1];
                    place--;
                }
                crossings[place] = value;
            }
            float *line = coverage + (size_t)row * width;
            for (int64_t pair = 0; pair + 1 < found; pair += 2) {
                double from = fmax(crossings[pair], 0.0);
                double to = fmin(crossings[pair + 1], (double)width);
                for (int32_t column = (int32_t)floor(from); column < width && column < to;
                     column++) {
                    double covered = fmin(to, column + 1.0) - fmax(from, (double)column);
                    if (covered > 0) {
                        line[column] += (float)(covered / 4.0);
                    }
                }
            }
        }
    }
    free(crossings);
}

typedef struct GraphicsShadowText {
    float *coverage;
    int32_t width, height;
    double left, top, scale, x, y, size, slant;
} GraphicsShadowText;

// A glyph's coverage, read from its distance field in the atlas.
static void graphics_shadow_glyph(void *context, const GraphicsGlyph *glyph, const double box[5]) {
    GraphicsShadowText *at = context;
    if (glyph->width <= 0 || glyph->height <= 0 ||
        glyph->layer >= graphics_atlas.layer_count) {
        return;
    }
    double reach = at->slant * box[3];
    double from_x = (at->x + box[0] - fmax(0.0, -reach) - at->left) * at->scale;
    double to_x = (at->x + box[0] + box[2] + fmax(0.0, reach) - at->left) * at->scale;
    double from_y = (at->y + box[1] - at->top) * at->scale;
    double to_y = (at->y + box[1] + box[3] - at->top) * at->scale;
    // Distance field units to mask pixels.
    // (An image has the coverage itself.)
    double per_pixel = glyph->image != 0
                           ? 1.0 / 255.0
                           : at->size / GRAPHICS_GLYPH_EM * at->scale / GRAPHICS_GLYPH_SPREAD;
    double edge = glyph->image != 0 ? 0.0 : 0.5;
    for (int32_t row = (int32_t)fmax(floor(from_y), 0); row < at->height && row < to_y; row++) {
        double local_y = at->top + (row + 0.5) / at->scale - at->y;
        double gy = (local_y - box[1]) / box[3] * glyph->height;
        if (gy < 0 || gy >= glyph->height) {
            continue;
        }
        double leaned = at->slant * (box[4] - local_y);
        for (int32_t column = (int32_t)fmax(floor(from_x), 0); column < at->width && column < to_x;
             column++) {
            double local_x = at->left + (column + 0.5) / at->scale - at->x - leaned;
            double gx = (local_x - box[0]) / box[2] * glyph->width;
            if (gx < 0 || gx >= glyph->width) {
                continue;
            }
            int32_t px = glyph->x + (int32_t)gx, py = glyph->y + (int32_t)gy;
            double distance =
                graphics_atlas.layers[glyph->layer].pixels[((size_t)py * GRAPHICS_ATLAS + px) * 4 + 3] -
                (glyph->image != 0 ? 0.0 : 128.0);
            double covered = fmin(fmax(distance * per_pixel + edge, 0.0), 1.0);
            float *cell = at->coverage + (size_t)row * at->width + column;
            if (covered > *cell) {
                *cell = (float)covered;
            }
        }
    }
}

// Blurs `coverage` (`width` by `height`) by `sigma` pixels and packs it into
// the atlas as the mask `key`.
static const GraphicsShadowMask *graphics_shadow_pack(uint64_t key, float *coverage,
                                                      int32_t width, int32_t height, double sigma,
                                                      const double box[4]) {
    if (sigma > 0.1) {
        int32_t radii[3];
        graphics_shadow_boxes(sigma, radii);
        float *spare = malloc((size_t)width * height * sizeof *spare);
        for (int pass = 0; pass < 3; pass++) {
            graphics_shadow_pass(coverage, spare, width, height, radii[pass], true);
            graphics_shadow_pass(spare, coverage, width, height, radii[pass], false);
        }
        free(spare);
    }
    unsigned char *pixels = malloc((size_t)width * height * 4);
    for (size_t index = 0; index < (size_t)width * height; index++) {
        float value = coverage[index];
        pixels[4 * index] = pixels[4 * index + 1] = pixels[4 * index + 2] = 255;
        pixels[4 * index + 3] =
            (unsigned char)lrint(fmin(fmax(value, 0.0f), 1.0f) * 255.0);
    }
    int32_t x = 0, y = 0, layer = 0;
    bool placed = graphics_atlas_place(width, height, &x, &y, &layer);
    GraphicsShadowMask *mask = &graphics_shadow_masks[graphics_shadow_next];
    graphics_shadow_next = (graphics_shadow_next + 1) % GRAPHICS_SHADOW_MASKS;
    *mask = (GraphicsShadowMask){0};
    if (placed) {
        graphics_atlas_copy(pixels, width, height, x, y, layer);
        *mask = (GraphicsShadowMask){
            .key = key,
            .generation = graphics_atlas.generation,
            .x = x,
            .y = y,
            .width = width,
            .height = height,
            .layer = layer,
            .left = box[0],
            .top = box[1],
            .across = box[2],
            .down = box[3],
        };
    }
    free(pixels);
    return placed ? mask : NULL;
}

// How many mask pixels a unit of the shape's space takes: its transform's
// scale (twice that for small blurs, whose edges show), less when the mask
// would be too big for the atlas.
static double graphics_shadow_scale(const double *transform, double blur, double across,
                                    double down) {
    double scale = sqrt(fabs(transform[0] * transform[3] - transform[1] * transform[2]));
    if (scale <= 0) {
        return 0;
    }
    if (blur * scale < 6.0) {
        scale *= 2.0;
    }
    double biggest = fmax(across, down) * scale;
    if (biggest > GRAPHICS_SHADOW_SIDE) {
        scale *= GRAPHICS_SHADOW_SIDE / biggest;
    }
    return scale;
}

// Draws a mask moved by (`dx`, `dy`), tinted with `color`.
static void graphics_shadow_draw(GraphicsFrame *frame, const double *transform,
                                 const GraphicsShadowMask *mask, const double *shadow,
                                 double width, double height) {
    GraphicsImage image = {
        .x = mask->x, .y = mask->y, .width = mask->width, .height = mask->height,
        .layer = mask->layer};
    double place[4] = {mask->left + shadow[4], mask->top + shadow[5], mask->across, mask->down};
    static const double whole[4] = {0, 0, -1, -1};
    graphics_sprite(frame, transform, shadow, &image, place, whole, true, false, false, width,
                    height);
}

// The shadow `shadow` (color(4) x y blur) of a polygon.
static void graphics_shadow_polygon(GraphicsFrame *frame, const double *transform,
                                    const double *points, int64_t count, const double *shadow,
                                    double width, double height) {
    if (count < 3 || shadow[3] <= 0.0) {
        return;
    }
    double blur = fmax(shadow[6], 0.0);
    double low_x = points[0], high_x = points[0], low_y = points[1], high_y = points[1];
    for (int64_t index = 1; index < count; index++) {
        low_x = fmin(low_x, points[2 * index]);
        high_x = fmax(high_x, points[2 * index]);
        low_y = fmin(low_y, points[2 * index + 1]);
        high_y = fmax(high_y, points[2 * index + 1]);
    }
    // A Gaussian of sigma blur / 2 (as CSS) fades out by 3 sigma.
    double margin = 1.5 * blur + 1.0;
    double box[4] = {low_x - margin, low_y - margin, high_x - low_x + 2 * margin,
                     high_y - low_y + 2 * margin};
    double scale = graphics_shadow_scale(transform, blur, box[2], box[3]);
    if (scale <= 0) {
        return;
    }
    uint64_t key = 1469598103934665603ull;
    double header[3] = {blur, scale, (double)count};
    key = graphics_shadow_hash(key, header, 3);
    key = graphics_shadow_hash(key, points, 2 * count);
    const GraphicsShadowMask *mask = graphics_shadow_found(key);
    if (mask == NULL) {
        int32_t mask_width = (int32_t)ceil(box[2] * scale);
        int32_t mask_height = (int32_t)ceil(box[3] * scale);
        if (mask_width <= 0 || mask_height <= 0) {
            return;
        }
        box[2] = mask_width / scale;
        box[3] = mask_height / scale;
        double *moved = malloc((size_t)count * 2 * sizeof *moved);
        for (int64_t index = 0; index < count; index++) {
            moved[2 * index] = (points[2 * index] - box[0]) * scale;
            moved[2 * index + 1] = (points[2 * index + 1] - box[1]) * scale;
        }
        float *coverage = calloc((size_t)mask_width * mask_height, sizeof *coverage);
        graphics_shadow_fill(coverage, mask_width, mask_height, moved, count);
        mask = graphics_shadow_pack(key, coverage, mask_width, mask_height, blur / 2.0 * scale,
                                    box);
        free(coverage);
        free(moved);
    }
    if (mask != NULL) {
        graphics_shadow_draw(frame, transform, mask, shadow, width, height);
    }
}

// The shadow of a text, at (x, y) in its space.
static void graphics_shadow_text(GraphicsFrame *frame, const double *transform,
                                 const GraphicsText *text, double x, double y, double slant,
                                 const double *shadow, double width, double height) {
    if (shadow[3] <= 0.0 || text->length == 0) {
        return;
    }
    double blur = fmax(shadow[6], 0.0);
    double across = 0, down = 0;
    graphics_text_walk(text, NULL, NULL, &across, &down);
    double lean = fabs(slant) * down;
    double margin = 1.5 * blur + 1.0 + text->size * 0.25 + lean;
    double box[4] = {x - margin, y - margin, across + 2 * margin, down + 2 * margin};
    double scale = graphics_shadow_scale(transform, blur, box[2], box[3]);
    if (scale <= 0) {
        return;
    }
    uint64_t key = 7809847782465536322ull;
    double header[10] = {blur,       scale,       x,          y,           slant,
                         text->size, text->wrap,  text->align, text->line_height,
                         text->spacing + text->font_number * 1000.0 + (text->crisp ? 0.5 : 0.0)};
    key = graphics_shadow_hash(key, header, 10);
    for (int64_t index = 0; index < text->length; index++) {
        key = (key ^ (unsigned char)text->text[index]) * 1099511628211ull;
    }
    const GraphicsShadowMask *mask = graphics_shadow_found(key);
    if (mask == NULL) {
        int32_t mask_width = (int32_t)ceil(box[2] * scale);
        int32_t mask_height = (int32_t)ceil(box[3] * scale);
        if (mask_width <= 0 || mask_height <= 0) {
            return;
        }
        box[2] = mask_width / scale;
        box[3] = mask_height / scale;
        float *coverage = calloc((size_t)mask_width * mask_height, sizeof *coverage);
        GraphicsShadowText drawn = {coverage, mask_width, mask_height, box[0], box[1],
                                    scale,    x,          y,           text->size, slant};
        double ignored_width = 0, ignored_height = 0;
        graphics_text_walk(text, graphics_shadow_glyph, &drawn, &ignored_width, &ignored_height);
        mask = graphics_shadow_pack(key, coverage, mask_width, mask_height, blur / 2.0 * scale,
                                    box);
        free(coverage);
    }
    if (mask != NULL) {
        graphics_shadow_draw(frame, transform, mask, shadow, width, height);
    }
}

// Adds a light to the scene's uniforms: `position` (w 0 for a sun, 1 for a
// lamp, more for a spot), `color` (w the range) and a spot's `cone` (its
// direction and the cosine where it ends; NULL for the others).
static void graphics_light(GraphicsScene3 *scene, const double position[4], const double color[3],
                           double intensity, double range, const double *cone) {
    float *block = scene->frame->views + (size_t)scene->view * GRAPHICS_VIEW_FLOATS;
    int count = (int)block[7];
    if (count >= GRAPHICS_LIGHTS) {
        return;
    }
    float *light = block + 8 + count * 8;
    for (int index = 0; index < 4; index++) {
        light[index] = (float)position[index];
        if (index < 3) {
            // Filmic scenes add up light as it is, not as screens show it.
            double part = scene->filmic ? pow(fmax(color[index], 0.0), 2.2) : color[index];
            light[4 + index] = (float)(part * intensity);
        }
        if (cone != NULL) {
            block[GRAPHICS_VIEW_CONES + 4 * count + index] = (float)cone[index];
        }
    }
    light[7] = (float)range;
    block[7] = (float)(count + 1);
}

// How much a matrix that scales every way alike does.
static double graphics_scale_of(const double matrix[16]) {
    return sqrt(matrix[0] * matrix[0] + matrix[1] * matrix[1] + matrix[2] * matrix[2]);
}

// Where a pose (at(3), rotate(3), scale) puts a solid, in the space `around`:
// scaled, turned around x, y, then z, then moved.
static void graphics_pose(const double around[16], const double *pose, double out[16]) {
    double s = pose[6];
    if (pose[3] == 0.0 && pose[4] == 0.0 && pose[5] == 0.0) {
        // Not turned, as most are.
        double moved[3];
        graphics_point_through(around, pose, moved);
        for (int column = 0; column < 3; column++) {
            for (int row = 0; row < 3; row++) {
                out[4 * column + row] = around[4 * column + row] * s;
            }
            out[4 * column + 3] = 0.0;
        }
        memcpy(out + 12, moved, sizeof moved);
        out[15] = 1.0;
        return;
    }
    double cx = cos(pose[3]), sx = sin(pose[3]);
    double cy = cos(pose[4]), sy = sin(pose[4]);
    double cz = cos(pose[5]), sz = sin(pose[5]);
    double placed[16] = {
        s * cz * cy, s * sz * cy, -s * sy, 0,
        s * (cz * sy * sx - sz * cx), s * (sz * sy * sx + cz * cx), s * cy * sx, 0,
        s * (cz * sy * cx + sz * sx), s * (sz * sy * cx - cz * sx), s * cy * cx, 0,
        pose[0], pose[1], pose[2], 1,
    };
    graphics_multiply(around, placed, out);
}

// The view of the scene's main light, looking along `toward` reversed at
// `size` metres around `target`, as the shadow map is drawn: in the uniforms.
static void graphics_shadow_view(GraphicsScene3 *scene, const double toward[3],
                                 const double target[3], double size) {
    double side[3], upward[3];
    const double up[3] = {0, fabs(toward[1]) < 0.99 ? 1 : 0, fabs(toward[1]) < 0.99 ? 0 : 1};
    graphics_cross(up, toward, side);
    graphics_normalize(side);
    graphics_cross(toward, side, upward);
    double texel = size / GRAPHICS_SHADOW_MAP;
    // Moved by whole texels, so that edges keep still as the target moves.
    double x = side[0] * target[0] + side[1] * target[1] + side[2] * target[2];
    double y = upward[0] * target[0] + upward[1] * target[1] + upward[2] * target[2];
    double z = toward[0] * target[0] + toward[1] * target[1] + toward[2] * target[2];
    x = floor(x / texel) * texel;
    y = floor(y / texel) * texel;
    // From 0 (nearest the light) to 1, twice as deep as it is wide.
    double across = 2 / size, deep = 1 / (2 * size);
    double matrix[16] = {
        side[0] * across, upward[0] * across, -toward[0] * deep, 0,
        side[1] * across, upward[1] * across, -toward[1] * deep, 0,
        side[2] * across, upward[2] * across, -toward[2] * deep, 0,
        -x * across,      -y * across,        0.5 + z * deep,    1,
    };
    float *block = scene->frame->views + (size_t)scene->view * GRAPHICS_VIEW_FLOATS;
    float *shade = block + GRAPHICS_VIEW_SHADE;
    shade[1] = 1.0f;
    shade[2] = (float)(texel * 2.5);
    shade[3] = 1.0f / GRAPHICS_SHADOW_MAP;
    for (int index = 0; index < 16; index++) {
        block[GRAPHICS_VIEW_SHADOW + index] = (float)matrix[index];
    }
}

static void graphics_label_3d(GraphicsScene3 *scene, const double *values, int64_t count,
                              const double center[3], const double color[4]) {
    GraphicsFrame *frame = scene->frame;
    double read[5] = {values[7], values[8], -1.0, values[9], values[10]};
    char *kept = NULL;
    GraphicsText text = graphics_text_read(read, count, values + 14, &kept);
    frame->pick = (int32_t)values[12];
    GraphicsText3D drawn = {.frame = frame, .camera = &scene->camera, .color = color};
    memcpy(drawn.center, center, sizeof drawn.center);
    GraphicsGlyphAt glyph_at = graphics_glyph_3d;
    bool shown = true;
    if (values[11] != 0.0) {
        // Crisp: at the whole pixels to the em it covers where it stands,
        // placed on whole pixels of the surface.
        shown = graphics_crisp_label(&drawn, &text, scene->width, scene->height);
        glyph_at = graphics_glyph_crisp_3d;
    } else {
        // Measured first: glyphs are placed around the box's center.
        graphics_text_walk(&text, NULL, NULL, &drawn.box_width, &drawn.box_height);
        // (Letters go a little out of their box.)
        shown = frame->picking ||
                !graphics_out_of_view(scene, center,
                                      hypot(drawn.box_width, drawn.box_height) / 2 + text.size);
    }
    size_t first = frame->vertex_count;
    if (!shown) {
        // Out of view: nothing to draw.
    } else if (frame->picking) {
        // A click anywhere on the label's box finds it.
        static const GraphicsGlyph whole = {.width = 1, .height = 1};
        double box[5] = {0, 0, drawn.box_width, drawn.box_height, 0};
        glyph_at(&drawn, &whole, box);
    } else {
        double ignored_width = 0, ignored_height = 0;
        graphics_text_walk(&text, glyph_at, &drawn, &ignored_width, &ignored_height);
    }
    graphics_item_done(scene, first, GRAPHICS_CLEAR_SOLID, false, center);
    free(kept);
}

// The solids and lights from `at` on, placed by `model`, their colors
// multiplied by `tint` when there is one, up to the end of the scene or of
// the group. Gives the place after it, or -1 when the list is malformed.
static int64_t graphics_solids(GraphicsScene3 *scene, const double *list, int64_t at,
                               int64_t length, const double model[16], const double *tint) {
    GraphicsFrame *frame = scene->frame;
    static const double whole[3] = {1, 1, 1};
#define GRAPHICS_NEED(count)                       \
    if ((count) < 0 || at + (count) > length) {    \
        frame->problem = "a draw list ends early"; \
        return -1;                                 \
    }
    while (at < length) {
        int operation = (int)list[at++];
        const double *values = list + at;
        size_t first = frame->vertex_count;
        double placed[16];
        // The solids with a pose and a material.
        bool solid = (operation >= GRAPHICS_BOX && operation <= GRAPHICS_MESH) ||
                     operation == GRAPHICS_SHAPE || operation == GRAPHICS_TUBE;
        GraphicsMaterial material = {0};
        const double *own = values + 16;
        if (solid) {
            GRAPHICS_NEED(17);
            graphics_pose(model, values, placed);
            material = graphics_material(frame, values + 7, tint);
        }
        switch (operation) {
        case GRAPHICS_END_3D:
        case GRAPHICS_GROUP_END:
            return at;
        case GRAPHICS_GROUP:
            GRAPHICS_NEED(7);
            graphics_pose(model, values, placed);
            at = graphics_solids(scene, list, at + 7, length, placed, tint);
            if (at < 0) {
                return -1;
            }
            break;
        case GRAPHICS_BOX: {
            GRAPHICS_NEED(20);
            if (own[3] > 0.0) {
                graphics_draw_shape(scene, placed, &material,
                                    graphics_shape(scene, GRAPHICS_SHAPE_ROUND_BOX, own, 4, 0),
                                    whole);
            } else {
                graphics_draw_shape(scene, placed, &material,
                                    graphics_shape(scene, GRAPHICS_SHAPE_BOX, own, 0, 0), own);
            }
            at += 20;
            break;
        }
        case GRAPHICS_SPHERE: {
            GRAPHICS_NEED(18);
            const double radius[3] = {own[0], own[0], own[0]};
            double real = fabs(own[0]) * graphics_scale_of(placed);
            int32_t sides = graphics_fitting_sides(scene, own[1], placed + 12, real, real, 48);
            graphics_draw_shape(scene, placed, &material,
                                graphics_shape(scene, GRAPHICS_SHAPE_SPHERE, own + 1, 0, sides),
                                radius);
            at += 18;
            break;
        }
        case GRAPHICS_PLANE: {
            GRAPHICS_NEED(18);
            const double size[3] = {own[0], 0.0, own[1]};
            graphics_draw_shape(scene, placed, &material,
                                graphics_shape(scene, GRAPHICS_SHAPE_PLANE, own, 0, 0), size);
            at += 18;
            break;
        }
        case GRAPHICS_SHAPE: {
            GRAPHICS_NEED(21);
            int32_t kind = (int32_t)own[0], sides = 0;
            // The radius of what is round, and how far the solid goes.
            double radius = 0, around = 0;
            switch (kind) {
            case GRAPHICS_SHAPE_CYLINDER:
                radius = fmax(own[1], own[2]);
                around = hypot(radius, own[3] / 2);
                break;
            case GRAPHICS_SHAPE_TORUS:
                radius = around = own[1] + own[2];
                break;
            case GRAPHICS_SHAPE_CAPSULE:
                radius = own[1];
                around = fmax(radius, own[2] / 2);
                break;
            case GRAPHICS_SHAPE_RING:
                radius = around = own[2];
                break;
            default:
                break;
            }
            if (kind != GRAPHICS_SHAPE_REGULAR) {
                double scale = graphics_scale_of(placed);
                sides = graphics_fitting_sides(scene, own[4], placed + 12, radius * scale,
                                               around * scale, 48);
            }
            graphics_draw_shape(scene, placed, &material,
                                graphics_shape(scene, kind, own + 1, 3, sides), whole);
            at += 21;
            break;
        }
        case GRAPHICS_TUBE: {
            GRAPHICS_NEED(20);
            int64_t count = (int64_t)own[3];
            GRAPHICS_NEED(20 + 3 * count);
            // As near as the nearest place it goes through.
            int32_t sides = own[2] > 0.0 || count == 0 ? graphics_sides(own[2]) : 0;
            if (sides == 0) {
                double scale = graphics_scale_of(placed), nearest = 1e300;
                for (int64_t point = 0; point < count; point++) {
                    double place[3];
                    graphics_point_through(placed, own + 4 + 3 * point, place);
                    nearest = fmin(nearest, graphics_distance(place, scene->eye));
                }
                const double there[3] = {scene->eye[0] + nearest, scene->eye[1], scene->eye[2]};
                sides = graphics_fitting_sides(scene, 0.0, there, own[0] * scale, own[0] * scale,
                                               16);
            }
            graphics_draw_shape(
                scene, placed, &material,
                graphics_shape(scene, GRAPHICS_SHAPE_TUBE, own, 4 + 3 * count, sides), whole);
            at += 20 + 3 * count;
            break;
        }
        case GRAPHICS_MESH: {
            GRAPHICS_NEED(18);
            int64_t count = (int64_t)own[1];
            GRAPHICS_NEED(19 + 3 * count);
            int64_t triangles = (int64_t)own[2 + 3 * count];
            GRAPHICS_NEED(20 + 3 * count + 3 * triangles);
            int64_t turned = (int64_t)own[3 + 3 * count + 3 * triangles];
            GRAPHICS_NEED(21 + 3 * count + 3 * triangles + 3 * turned);
            int64_t located = (int64_t)own[4 + 3 * count + 3 * triangles + 3 * turned];
            int64_t numbers = 5 + 3 * count + 3 * triangles + 3 * turned + 2 * located;
            GRAPHICS_NEED(16 + numbers);
            graphics_draw_shape(scene, placed, &material,
                                graphics_shape(scene,
                                               material.image != NULL ? GRAPHICS_SHAPE_MESH
                                                                      : GRAPHICS_SHAPE_PLAIN_MESH,
                                               own, numbers, 0),
                                whole);
            at += 16 + numbers;
            break;
        }
        case GRAPHICS_MODEL: {
            GRAPHICS_NEED(16);
            graphics_pose(model, values, placed);
            frame->pick = (int32_t)values[12];
            double color[4];
            for (int index = 0; index < 4; index++) {
                color[index] = values[7 + index] * (tint != NULL ? tint[index] : 1.0);
            }
            int64_t count = (int64_t)values[15];
            GRAPHICS_NEED(16 + count);
            GraphicsModel *read = graphics_frame_model(values[11]);
            if (read != NULL) {
                char *name = malloc((size_t)count + 1);
                for (int64_t index = 0; index < count; index++) {
                    name[index] = (char)(int)values[16 + index];
                }
                name[count] = '\0';
                graphics_model_move(read, name, values[13], values[14] != 0.0);
                free(name);
                graphics_model(scene, placed, color, read);
            }
            at += 16 + count;
            break;
        }
        case GRAPHICS_LABEL: {
            GRAPHICS_NEED(14);
            int64_t count = (int64_t)values[13];
            GRAPHICS_NEED(14 + count);
            double center[3], color[4];
            graphics_point_through(model, values, center);
            for (int index = 0; index < 4; index++) {
                color[index] = values[3 + index] * (tint != NULL ? tint[index] : 1.0);
            }
            graphics_label_3d(scene, values, count, center, color);
            at += 14 + count;
            break;
        }
        case GRAPHICS_SPRITE_3D: {
            GRAPHICS_NEED(14);
            double center[3], color[4];
            graphics_point_through(model, values, center);
            for (int index = 0; index < 4; index++) {
                color[index] = values[3 + index] * (tint != NULL ? tint[index] : 1.0);
            }
            frame->pick = (int32_t)values[13];
            const GraphicsImage *image = graphics_frame_image(values[7]);
            double length = sqrt(model[0] * model[0] + model[1] * model[1] + model[2] * model[2]);
            if (frame->picking ||
                (image != NULL &&
                 !graphics_out_of_view(scene, center, hypot(values[8], values[9]) / 2 * length))) {
                graphics_sprite_3d(scene, center, values[8] * length, values[9] * length,
                                   values[10], color, image, values[11] != 0.0, values[12] != 0.0);
            }
            graphics_item_done(scene, first,
                               values[12] != 0.0 ? GRAPHICS_GLOWING_TWO_SIDED : GRAPHICS_CLEAR_TWO_SIDED,
                               false, center);
            at += 14;
            break;
        }
        case GRAPHICS_LINE_3D: {
            GRAPHICS_NEED(8);
            int64_t count = (int64_t)values[7];
            GRAPHICS_NEED(8 + 3 * count);
            double middle[3] = {0, 0, 0}, color[4];
            for (int index = 0; index < 4; index++) {
                color[index] = values[index] * (tint != NULL ? tint[index] : 1.0);
            }
            bool glow = values[6] != 0.0;
            frame->pick = -1;
            // (A line takes no clicks, and hides nothing from them.)
            if (!frame->picking) {
                graphics_line_3d(scene, model, values + 8, count, values[5] != 0.0, values[4],
                                 color, glow, middle);
            }
            graphics_item_done(scene, first,
                               glow               ? GRAPHICS_GLOWING_TWO_SIDED
                               : color[3] < 0.999 ? GRAPHICS_CLEAR_TWO_SIDED
                                                  : GRAPHICS_SOLID_TWO_SIDED,
                               false, middle);
            at += 8 + 3 * count;
            break;
        }
        case GRAPHICS_INSTANCES: {
            GRAPHICS_NEED(3);
            int64_t each = values[0] != 0.0 ? 11 : 7;
            int64_t count = (int64_t)values[1], size = (int64_t)values[2];
            GRAPHICS_NEED(3 + size + count * each);
            const double *place = values + 3 + size;
            for (int64_t index = 0; index < count; index++, place += each) {
                double color[4];
                const double *given = tint;
                if (each == 11) {
                    for (int part = 0; part < 4; part++) {
                        color[part] = place[7 + part] * (tint != NULL ? tint[part] : 1.0);
                    }
                    given = color;
                }
                graphics_pose(model, place, placed);
                if (graphics_solids(scene, values + 3, 0, size, placed, given) < 0) {
                    return -1;
                }
            }
            at += 3 + size + count * each;
            break;
        }
        case GRAPHICS_SUN: {
            GRAPHICS_NEED(7);
            // Toward the light, as the shaders want it.
            double toward[4] = {-values[0], -values[1], -values[2], 0.0};
            graphics_normalize(toward);
            graphics_light(scene, toward, values + 3, values[6], 0.0, NULL);
            at += 7;
            break;
        }
        case GRAPHICS_LAMP: {
            GRAPHICS_NEED(8);
            double position[4] = {0, 0, 0, 1.0};
            graphics_point_through(model, values, position);
            graphics_light(scene, position, values + 3, values[6], values[7], NULL);
            at += 8;
            break;
        }
        case GRAPHICS_SPOT: {
            GRAPHICS_NEED(13);
            double position[4] = {0, 0, 0, 3.0 + values[12]};
            double cone[4] = {0, 0, 0, values[11]};
            graphics_point_through(model, values, position);
            for (int row = 0; row < 3; row++) {
                cone[row] = model[row] * values[3] + model[4 + row] * values[4] +
                            model[8 + row] * values[5];
            }
            graphics_normalize(cone);
            graphics_light(scene, position, values + 6, values[9], values[10], cone);
            at += 13;
            break;
        }
        default:
            frame->problem = "a draw list holds an unknown item";
            return -1;
        }
        if (solid) {
            graphics_solid_done(scene, first, &material, placed + 12);
        }
    }
#undef GRAPHICS_NEED
    return at;
}

// A 3D scene, from `at` (after its operation) to its end, filling `within`
// (left, top, width, height), or the whole surface of `width` by `height`.
// Gives the place after it, or -1 when the list is malformed.
static int64_t graphics_scene(GraphicsFrame *frame, const double *list, int64_t at, int64_t length,
                              const double *within, double width, double height) {
    if (at + 25 > length) {
        frame->problem = "a draw list ends early";
        return -1;
    }
    const double *values = list + at;
    const double whole[4] = {0.0, 0.0, width, height};
    GraphicsScene3 scene = {
        .frame = frame,
        .eye = {values[0], values[1], values[2]},
        .width = width,
        .height = height,
        .view = graphics_view(frame),
        .filmic = values[23] > 0.0,
        .plain = true,
        .number = ++graphics_shapes.scenes,
    };
    graphics_camera(&scene.camera, values, within != NULL ? within : whole, width, height);
    float *block = frame->views + (size_t)scene.view * GRAPHICS_VIEW_FLOATS;
    for (int index = 0; index < 16; index++) {
        block[GRAPHICS_VIEW_CAMERA + index] = (float)scene.camera.from_eye[index];
    }
    for (int index = 0; index < 3; index++) {
        double sky = values[12 + index], ground = values[15 + index];
        block[index] = (float)values[index];
        block[4 + index] = (float)(scene.filmic ? pow(fmax(sky, 0.0), 2.2) : sky);
        block[GRAPHICS_VIEW_GROUND + index] =
            (float)(scene.filmic ? pow(fmax(ground, 0.0), 2.2) : ground);
        block[GRAPHICS_VIEW_FOG + index] = (float)values[18 + index];
    }
    block[3] = 1.0f;
    block[GRAPHICS_VIEW_GROUND + 3] = (float)values[23];
    block[GRAPHICS_VIEW_FOG + 3] = (float)values[22];
    block[GRAPHICS_VIEW_SHADE] = (float)values[21];
    graphics_segment(frame, GRAPHICS_SOLID, 1, scene.view);
    if (within != NULL) {
        graphics_cut_scene(frame, within, width, height);
    }
    frame->item_count = 0;
    frame->placed_count = 0;
    scene.first = (uint32_t)frame->vertex_count;
    static const double identity[16] = {1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1};
    double size = values[24];
    scene.shadowed = size > 0.0;
    graphics_planes(&scene);
    at = graphics_solids(&scene, list, at + 25, length, identity, NULL);
    if (at < 0 || frame->picking) {
        return at;
    }
    if (size > 0.0) {
        // The main light is the scene's first.
        block = frame->views + (size_t)scene.view * GRAPHICS_VIEW_FLOATS;
        double toward[3] = {block[8], block[9], block[10]};
        if (block[7] >= 1.0f && block[11] == 0.0f) {
            graphics_shadow_view(&scene, toward, values + 3, size);
        } else {
            size = 0.0;
        }
    }
    graphics_scene_done(&scene, size > 0.0);
    return at;
}

// Adds what a draw list holds to the frame; `flat` is the view of its 2D.
static void graphics_encode_list(GraphicsFrame *frame, const double *list, int64_t length,
                                 double width, double height, int32_t flat) {
    int64_t at = 0;
#define GRAPHICS_NEED(count)                       \
    if ((count) < 0 || at + (count) > length) {    \
        frame->problem = "a draw list ends early"; \
        return;                                    \
    }
    // A shadow waiting for the item after it.
    double shadow_numbers[7];
    bool shadow_waiting = false;
    // The part of the surface the next 3D scene fills.
    double area_numbers[4];
    bool area_waiting = false;
    while (at < length) {
        int operation = (int)list[at++];
        const double *shadow = shadow_waiting ? shadow_numbers : NULL;
        shadow_waiting = false;
        switch (operation) {
        case GRAPHICS_SHADOW:
            GRAPHICS_NEED(7);
            memcpy(shadow_numbers, list + at, sizeof shadow_numbers);
            shadow_waiting = true;
            at += 7;
            break;
        case GRAPHICS_CLEAR:
            GRAPHICS_NEED(4);
            for (int index = 0; index < 4; index++) {
                frame->clear[index] = (float)list[at + index];
            }
            at += 4;
            break;
        case GRAPHICS_AREA_3D:
            GRAPHICS_NEED(4);
            memcpy(area_numbers, list + at, sizeof area_numbers);
            area_waiting = true;
            at += 4;
            break;
        case GRAPHICS_BEGIN_3D: {
            bool part = area_waiting && area_numbers[2] > 0.0 && area_numbers[3] > 0.0;
            area_waiting = false;
            at = graphics_scene(frame, list, at, length, part ? area_numbers : NULL, width, height);
            if (at < 0) {
                return;
            }
            graphics_segment(frame, GRAPHICS_FLAT, 0, flat);
            break;
        }
        case GRAPHICS_POLYGON: {
            GRAPHICS_NEED(16);
            int64_t count = (int64_t)list[at + 15];
            GRAPHICS_NEED(17 + 2 * count);
            int64_t dashes = (int64_t)list[at + 16 + 2 * count];
            GRAPHICS_NEED(17 + 2 * count + dashes);
            const double *points = list + at + 16;
            if (shadow != NULL) {
                graphics_shadow_polygon(frame, list + at, points, count, shadow, width,
                                        height);
            }
            graphics_polygon_fill(frame, list + at, points, count, list + at + 6, width,
                                  height);
            graphics_stroke(frame, list + at, points, count, true, list[at + 14],
                            list + at + 10, list + at + 17 + 2 * count, dashes, width, height);
            at += 17 + 2 * count + dashes;
            break;
        }
        case GRAPHICS_RECTANGLE: {
            GRAPHICS_NEED(21);
            int64_t dashes = (int64_t)list[at + 20];
            GRAPHICS_NEED(21 + dashes);
            const double *box = list + at + 15, *fill = list + at + 6, *line = list + at + 10;
            double radius = fmax(list[at + 19], 0.0), thick = list[at + 14];
            // Its outline, for what must be cut into triangles.
            int64_t count = 0;
            double *points = NULL;
            if (shadow != NULL) {
                points = graphics_rounded(box, radius, &count);
                graphics_shadow_polygon(frame, list + at, points, count, shadow, width, height);
            }
            if (fill[3] > 0.0 && radius <= 0.0) {
                static const double none[4] = {0, 0, 0, 0};
                graphics_box_2d(frame, list + at, box, 0.0, fill, 0.0, none, 0.0, width, height);
            } else if (fill[3] > 0.0 &&
                       !graphics_round(frame, list + at, box, radius, fill, 0.0, width, height)) {
                points = points != NULL ? points : graphics_rounded(box, radius, &count);
                graphics_polygon_fill(frame, list + at, points, count, fill, width, height);
            }
            if (thick > 0.0 && line[3] > 0.0 &&
                !(dashes == 0 &&
                  graphics_round(frame, list + at, box, radius, line, thick, width, height))) {
                points = points != NULL ? points : graphics_rounded(box, radius, &count);
                graphics_stroke(frame, list + at, points, count, true, thick, line,
                                list + at + 21, dashes, width, height);
            }
            free(points);
            at += 21 + dashes;
            break;
        }
        case GRAPHICS_ELLIPSE: {
            GRAPHICS_NEED(20);
            int64_t dashes = (int64_t)list[at + 19];
            GRAPHICS_NEED(20 + dashes);
            const double *shape = list + at + 15, *fill = list + at + 6, *line = list + at + 10;
            const double box[4] = {shape[0] - shape[2], shape[1] - shape[3], 2.0 * shape[2],
                                   2.0 * shape[3]};
            double thick = list[at + 14];
            enum { SIDES = 64 };
            double points[2 * SIDES];  // for what must be cut into triangles
            bool made = false;
#define GRAPHICS_ELLIPSE_POINTS()                                                  \
    for (int side = 0; !made && side < SIDES; side++) {                            \
        double angle = 2.0 * 3.14159265358979323846 * side / SIDES;                \
        points[2 * side] = shape[0] + shape[2] * cos(angle);                       \
        points[2 * side + 1] = shape[1] + shape[3] * sin(angle);                   \
    }                                                                              \
    made = true
            if (shadow != NULL) {
                GRAPHICS_ELLIPSE_POINTS();
                graphics_shadow_polygon(frame, list + at, points, SIDES, shadow, width,
                                        height);
            }
            if (fill[3] > 0.0 &&
                !graphics_round(frame, list + at, box, -1.0, fill, 0.0, width, height)) {
                GRAPHICS_ELLIPSE_POINTS();
                graphics_polygon_fill(frame, list + at, points, SIDES, fill, width, height);
            }
            if (thick > 0.0 && line[3] > 0.0 &&
                !(dashes == 0 &&
                  graphics_round(frame, list + at, box, -1.0, line, thick, width, height))) {
                GRAPHICS_ELLIPSE_POINTS();
                graphics_stroke(frame, list + at, points, SIDES, true, thick, line,
                                list + at + 20, dashes, width, height);
            }
#undef GRAPHICS_ELLIPSE_POINTS
            at += 20 + dashes;
            break;
        }
        case GRAPHICS_SPRITE: {
            GRAPHICS_NEED(23);
            int64_t swaps = (int64_t)list[at + 22];
            GRAPHICS_NEED(23 + 8 * swaps);
            const GraphicsImage *image =
                graphics_frame_image_swapped(list[at + 10], list + at + 23, swaps);
            if (image != NULL) {
                graphics_sprite(frame, list + at, list + at + 6, image, list + at + 11,
                                list + at + 15, list[at + 19] != 0.0, list[at + 20] != 0.0,
                                list[at + 21] != 0.0, width, height);
            }
            at += 23 + 8 * swaps;
            break;
        }
        case GRAPHICS_LINE: {
            GRAPHICS_NEED(13);
            int64_t count = (int64_t)list[at + 12];
            GRAPHICS_NEED(14 + 2 * count);
            int64_t dashes = (int64_t)list[at + 13 + 2 * count];
            GRAPHICS_NEED(14 + 2 * count + dashes);
            graphics_stroke(frame, list + at, list + at + 13, count, list[at + 11] != 0.0,
                            list[at + 10], list + at + 6, list + at + 14 + 2 * count, dashes,
                            width, height);
            at += 14 + 2 * count + dashes;
            break;
        }
        case GRAPHICS_CLIP:
            GRAPHICS_NEED(11);
            graphics_clip_push(frame, list + at, list + at + 6, width, height);
            at += 11;
            break;
        case GRAPHICS_UNCLIP:
            if (frame->clip_depth > 0) {
                frame->clip_depth--;
            }
            break;
        case GRAPHICS_TEXT: {
            GRAPHICS_NEED(21);
            int64_t count = (int64_t)list[at + 20];
            GRAPHICS_NEED(21 + count);
            if (!graphics_no_images) {
                char *kept = NULL;
                GraphicsText text = graphics_text_read(list + at + 10, count, list + at + 21, &kept);
                text.spacing = list[at + 16];
                text.crisp = list[at + 17] != 0.0;
                if (shadow != NULL) {
                    graphics_shadow_text(frame, list + at, &text, list[at + 18], list[at + 19],
                                         list[at + 15], shadow, width, height);
                }
                GraphicsText2D drawn = {frame,         list + at,     list + at + 6,
                                        list[at + 18], list[at + 19], width,
                                        height,        list[at + 15], text.crisp};
                double text_width = 0, text_height = 0;
                graphics_text_walk(&text, graphics_glyph_2d, &drawn, &text_width, &text_height);
                free(kept);
            }
            at += 21 + count;
            break;
        }
        case GRAPHICS_GRADIENT: {
            GRAPHICS_NEED(16);
            int64_t count = (int64_t)list[at + 15];
            GRAPHICS_NEED(16 + 5 * count);
            graphics_gradient(frame, list + at, list + at + 6, list[at + 10], list[at + 11],
                              list[at + 12] != 0.0, list + at + 13, list + at + 16,
                              list + at + 16 + 4 * count, count, width, height);
            at += 16 + 5 * count;
            break;
        }
        case GRAPHICS_QUIT:
            frame->quit = 1;
            break;
        case GRAPHICS_WINDOW: {
            // Another window's part: not this frame's.
            for (int text = 0; text < 2; text++) {
                GRAPHICS_NEED(1);
                int64_t count = (int64_t)list[at];
                GRAPHICS_NEED(1 + count);
                at += 1 + count;
            }
            GRAPHICS_NEED(3);
            int64_t count = (int64_t)list[at + 2];
            at += 3;
            GRAPHICS_NEED(count);
            at += count;
            break;
        }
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

// ----- How long frames take (`App.frame_times`) ---------------------------------

static struct {
    bool on;       // the app shows them
    double since;  // when those being counted began, in milliseconds; below 0 before any
    int frames;
    double work;   // how long the program took for them, in milliseconds
    char text[64];
    double left, top;  // where they are shown: in the safe area's corner
} graphics_times = {.since = -1};

// A frame was made at `now` (milliseconds), the program having worked `work`
// milliseconds on it; the text shown changes twice a second.
static void graphics_timed(double now, double work) {
    if (graphics_times.since < 0) {
        graphics_times.since = now;
        return;
    }
    graphics_times.frames++;
    graphics_times.work += work;
    double passed = now - graphics_times.since;
    if (passed >= 500.0) {
        snprintf(graphics_times.text, sizeof graphics_times.text, "%.0f fps, %.1f ms",
                 graphics_times.frames * 1000.0 / passed,
                 graphics_times.work / graphics_times.frames);
        graphics_times.since = now;
        graphics_times.frames = 0;
        graphics_times.work = 0;
    }
}

// Draws them over the frame, as a list of their own: a dark box, and the text
// in it.
static void graphics_times_show(GraphicsFrame *frame, double width, double height, int32_t flat) {
    double size = graphics_canvas_on() ? 8 : 14, edge = size / 2;
    size_t count = strlen(graphics_times.text);
    double list[64 + sizeof graphics_times.text] = {
        GRAPHICS_RECTANGLE, 1, 0, 0, 1, graphics_times.left, graphics_times.top,
        0, 0, 0, 0.7, 0, 0, 0, 0, 0,
        edge, edge, (double)count * size * 0.62 + size, 2 * size, edge, 0,
        GRAPHICS_TEXT, 1, 0, 0, 1, graphics_times.left, graphics_times.top,
        1, 1, 1, 1, -1, size, 0, 0, 1.25, 0, 0, 1, 2 * edge, edge + size * 0.375,
        (double)count,
    };
    int64_t length = 44;
    for (size_t index = 0; index < count; index++) {
        list[length++] = graphics_times.text[index];
    }
    frame->clip_depth = 0;
    graphics_encode_list(frame, list, length, width, height, flat);
}

static void graphics_encode_once(GraphicsFrame *frame, const double *list, int64_t length,
                                 double width, double height) {
    graphics_frame_reset(frame);
    if (!frame->picking) {
        graphics_shapes_frame();
    }
    int32_t flat = graphics_view(frame);  // 2D: no lights
    graphics_segment(frame, 0, 0, flat);
    graphics_encode_list(frame, list, length, width, height, flat);
    if (graphics_times.on && !frame->picking && frame->problem == NULL) {
        graphics_times_show(frame, width, height, flat);
    }
    graphics_quads_done(frame);
}

// Turns a draw list into the frame's triangles, for a surface of `width` by
// `height` logical pixels. Again when the atlas started over meanwhile: what
// came before then is elsewhere in it now.
static void graphics_encode(GraphicsFrame *frame, const double *list, int64_t length,
                            double width, double height) {
    if (frame->picking) {
        graphics_encode_once(frame, list, length, width, height);
        return;
    }
    // (0 stands for none.)
    graphics_atlas.frame += graphics_atlas.frame == UINT32_MAX ? 2 : 1;
    int32_t generation;
    int tries = 0;
    do {
        generation = graphics_atlas.generation;
        graphics_encode_once(frame, list, length, width, height);
    } while (generation != graphics_atlas.generation && ++tries < 3);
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

// The requests of the commands the runtime does for the app (`save`,
// `load`, `remove`; `graphics_requests` in Destrier), gathered until they
// are done: for each, a line "kind number key_bytes value_bytes", then the
// key and the value.
static char *graphics_requests_text = NULL;
static size_t graphics_requests_length = 0;

void destrier_graphics_requests(String *text) {
    if (text->length == 0) {
        return;
    }
    graphics_requests_text =
        realloc(graphics_requests_text, graphics_requests_length + (size_t)text->length + 1);
    memcpy(graphics_requests_text + graphics_requests_length, text->bytes, (size_t)text->length);
    graphics_requests_length += (size_t)text->length;
    graphics_requests_text[graphics_requests_length] = '\0';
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
    GRAPHICS_SHARED_LOCK();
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
        if (segment->kind == GRAPHICS_FLAT) {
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
            bool two_sided = frame.vertices[(size_t)first * GRAPHICS_VERTEX_FLOATS + 10] ==
                             GRAPHICS_PICK_TWO_SIDED;
            if (area == 0 || (area > 0 && !two_sided)) {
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
    GRAPHICS_SHARED_UNLOCK();
    return found >= 0 ? found : -1;
}

// The frame a page's drawing shows, and the one encoded last, each as a
// number telling frames apart (0 for none).
static double graphics_known = 0;
static double graphics_drawn = 0;

// Tells frames apart: by their numbers, their size, their files (one in the
// atlas is kept while it is there, so its address names it) and the atlas
// their places are in.
static uint64_t graphics_frame_hash(const List *list, const List *files, double width,
                                    double height) {
    uint64_t hash = graphics_numbers_hash((const double *)list->data, list->length,
                                          (uint64_t)(uint32_t)graphics_atlas.generation);
    for (int64_t index = 0; files != NULL && index < files->length; index++) {
        const String *file = ((String **)files->data)[index];
        hash = graphics_mix(hash, (uint64_t)(uintptr_t)file);
        hash = graphics_mix(hash, (uint64_t)file->length);
    }
    const double about[3] = {width, height, graphics_density};
    return graphics_numbers_hash(about, 3, hash);
}

// `hash` as a whole number JavaScript holds exactly, never 0.
static double graphics_hash_number(uint64_t hash) {
    return (double)((hash >> 12) | 1);
}

// A drawing's frame in a page (`graphics_frame` in Destrier, for graphics
// `canvas`): encodes `list`, drawing `files`, for a surface of `width` by
// `height` logical pixels, as the frame `destrier.js` reads next; gives its
// number of segments (0 for a malformed list), or -2, encoding nothing,
// when it is the frame the page says the drawing shows
// (`destrier_graphics_known`). The files are kept until the next frame.
int64_t destrier_graphics_frame(List *list, List *files, double width, double height) {
    destrier_retain(files);
    if (graphics_images_list != NULL) {
        destrier_release(graphics_images_list);
    }
    graphics_images_list = files;
    uint64_t about = graphics_frame_hash(list, files, width, height);
    if (graphics_known != 0 && graphics_known == graphics_hash_number(about)) {
        return -2;
    }
    graphics_encode(&graphics_frame, (const double *)list->data, list->length,
                    width > 0 ? width : 1.0, height > 0 ? height : 1.0);
    // (Again: the atlas may have started over meanwhile.)
    graphics_drawn = graphics_hash_number(graphics_frame_hash(list, files, width, height));
    return graphics_frame.problem != NULL ? 0 : (int64_t)graphics_frame.segment_count;
}

// ----- Layouts kept -----------------------------------------------------------------
//
// A window asks for its layout several times for one event: to find what is
// under the pointer, to follow the looks of its widgets, then to draw it
// (`ui_kept` in Destrier). The last ones are kept, by the app and the desk
// they were made for: those never change, and are held with the layout, so
// that their addresses name them. So are the last views, by the app, its
// state and its location: most events leave all three as they were.

typedef struct GraphicsKept {
    void *app, *desk, *place;
    List *made;
} GraphicsKept;

#define GRAPHICS_KEPT 2

// Of layouts (whose place is the desk itself), then of views.
static GraphicsKept graphics_kept[2][GRAPHICS_KEPT];
static size_t graphics_kept_next[2];

static void graphics_kept_drop(GraphicsKept kept) {
    if (kept.made != NULL) {
        destrier_release(kept.made);
        destrier_release(kept.place);
        destrier_release(kept.desk);
        destrier_release(kept.app);
    }
}

// What `make` gives, kept unless `desk` is NULL: a state that is no object.
List *destrier_ui_kept(void *app, void *desk, void *place, Closure *make, Adapter0 adapter) {
    List *made = NULL;
    if (desk == NULL) {
        adapter(make, &made);
        return made;
    }
    int kind = place == desk ? 0 : 1;
    GRAPHICS_SHARED_LOCK();
    for (size_t index = 0; index < GRAPHICS_KEPT; index++) {
        GraphicsKept *kept = &graphics_kept[kind][index];
        if (kept->made != NULL && kept->app == app && kept->desk == desk &&
            kept->place == place) {
            made = kept->made;
            destrier_retain(made);
            break;
        }
    }
    GRAPHICS_SHARED_UNLOCK();
    if (made != NULL) {
        return made;
    }
    adapter(make, &made);
    destrier_retain(made);
    destrier_retain(place);
    destrier_retain(desk);
    destrier_retain(app);
    GRAPHICS_SHARED_LOCK();
    size_t next = graphics_kept_next[kind];
    GraphicsKept before = graphics_kept[kind][next];
    graphics_kept[kind][next] = (GraphicsKept){app, desk, place, made};
    graphics_kept_next[kind] = (next + 1) % GRAPHICS_KEPT;
    GRAPHICS_SHARED_UNLOCK();
    graphics_kept_drop(before);
    return made;
}

#ifndef DESTRIER_WEB
static void graphics_kept_clear(void) {
    for (size_t index = 0; index < 2 * GRAPHICS_KEPT; index++) {
        GraphicsKept *kept = &graphics_kept[index / GRAPHICS_KEPT][index % GRAPHICS_KEPT];
        graphics_kept_drop(*kept);
        *kept = (GraphicsKept){0};
    }
}

// Lets go of the images and models read, and of the last frame (at the
// end of the program, so that they are not counted as leaks).
static void graphics_clear(void) {
    graphics_kept_clear();
    graphics_atlas_clear();
    for (size_t index = 0; index < graphics_models.count; index++) {
        GraphicsModel *model = &graphics_models.models[index];
        for (size_t part = 0; part < model->part_count; part++) {
            free(model->parts[part].vertices);
            free(model->parts[part].taken);
            if (model->parts[part].texture != NULL) {
                destrier_release(model->parts[part].texture);
            }
        }
        free(model->parts);
        destrier_release((void *)model->bytes);
    }
    graphics_models.count = 0;
    for (size_t slot = 0; slot < GRAPHICS_SHAPE_SLOTS; slot++) {
        while (graphics_shapes.slots[slot] != NULL) {
            GraphicsKeptShape *shape = graphics_shapes.slots[slot];
            graphics_shapes.slots[slot] = shape->next;
            graphics_shape_free(shape);
        }
    }
    free(graphics_shapes.corners);
    free(graphics_shapes.indices);
    graphics_shapes.corners = NULL;
    graphics_shapes.indices = NULL;
    graphics_shapes.count = graphics_shapes.capacity = 0;
    graphics_shapes.index_count = graphics_shapes.index_capacity = 0;
    graphics_shapes.generation++;
    for (size_t index = 0; index < graphics_fonts.count; index++) {
        if (graphics_fonts.fonts[index]->bytes != NULL) {
            destrier_release((void *)graphics_fonts.fonts[index]->bytes);
        }
        free(graphics_fonts.fonts[index]);
    }
    graphics_fonts.count = 0;
    free(graphics_glyphs.slots);
    graphics_glyphs.slots = NULL;
    graphics_glyphs.capacity = graphics_glyphs.count = 0;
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
#ifndef DESTRIER_WEB
static void graphics_serve(void);
#endif

// How deep in `graphics_send` the program is (an event watch must not
// send while it is).
static int graphics_sending = 0;

// ----- A canvas of fixed size (pixel art) --------------------------------------
//
// An app with a canvas (`App.canvas`) draws at that size, in art pixels: its
// frame is encoded for the canvas, drawn off screen at the canvas's size
// without smoothing, then shown scaled up (by the largest whole number that
// fits, unless the app asks for any scale) in the middle of the window, the
// rest filled with the border color. Its events are told in art pixels:
// the window's size is the canvas's, and points are moved and scaled back.
// A canvas that grows (`canvas_grow`) is the app's size at least, grown at
// its scale to fill as much of the window as whole art pixels can.
static struct {
    bool on;
    int32_t width, height;  // in art pixels, as shown now
    int32_t least_width, least_height;  // the app's `canvas`
    bool whole;             // scaled by whole numbers only
    bool grow;
    float border[4];
    // The window's size in device pixels (from the window, or the page) and
    // where the canvas goes in it: left, top, width, height, in device
    // pixels; and device pixels per logical pixel.
    double pixel_width, pixel_height;
    double place[4];
    double density;
} graphics_canvas = {.density = 1.0};

static bool graphics_canvas_on(void) {
    return graphics_canvas.on;
}

// Places the canvas in a window of `width` by `height` logical pixels,
// `graphics_canvas.pixel_width` by `pixel_height` device pixels.
static void graphics_canvas_place(double width, double height) {
    double pixel_width = graphics_canvas.pixel_width > 0 ? graphics_canvas.pixel_width : width;
    double pixel_height = graphics_canvas.pixel_height > 0 ? graphics_canvas.pixel_height : height;
    graphics_canvas.density = width > 0 ? pixel_width / width : 1.0;
    if (graphics_canvas.density <= 0) {
        graphics_canvas.density = 1.0;
    }
    double scale = fmin(pixel_width / graphics_canvas.least_width,
                        pixel_height / graphics_canvas.least_height);
    if (graphics_canvas.whole && scale >= 1.0) {
        scale = floor(scale);
    }
    if (scale <= 0) {
        scale = 1.0;
    }
    graphics_canvas.width = graphics_canvas.least_width;
    graphics_canvas.height = graphics_canvas.least_height;
    if (graphics_canvas.grow) {
        // A hair under whole art pixels counts as one (a scale that is not
        // whole gives sizes like 239.99999).
        double across = floor(pixel_width / scale + 1e-6), down = floor(pixel_height / scale + 1e-6);
        if (across > graphics_canvas.width && across <= 16384) {
            graphics_canvas.width = (int32_t)across;
        }
        if (down > graphics_canvas.height && down <= 16384) {
            graphics_canvas.height = (int32_t)down;
        }
    }
    double across = graphics_canvas.width * scale, down = graphics_canvas.height * scale;
    graphics_canvas.place[0] = floor(fmax(pixel_width - across, 0.0) / 2.0);
    graphics_canvas.place[1] = floor(fmax(pixel_height - down, 0.0) / 2.0);
    graphics_canvas.place[2] = across;
    graphics_canvas.place[3] = down;
}

// A point of the window (logical pixels) on the canvas (art pixels).
static void graphics_canvas_point(double *x, double *y) {
    double scale = graphics_canvas.place[2] / graphics_canvas.width;
    *x = (*x * graphics_canvas.density - graphics_canvas.place[0]) / scale;
    *y = (*y * graphics_canvas.density - graphics_canvas.place[1]) / scale;
}

// `event` told in art pixels, written into `out` (of `room` bytes); gives
// `event` itself when it holds no size or point.
static const char *graphics_canvas_event(const char *event, char *out, size_t room) {
    if (!graphics_canvas.on) {
        return event;
    }
    const char *end = strchr(event, '\n');
    if (end == NULL) {
        return event;
    }
    size_t kind_length = (size_t)(end - event);
    char kind[24];
    if (kind_length >= sizeof kind) {
        return event;
    }
    memcpy(kind, event, kind_length);
    kind[kind_length] = '\0';
    double values[8] = {0};
    int count = 0;
    const char *at = end + 1;
    while (count < 8 && *at != '\0') {
        char *after = NULL;
        values[count++] = strtod(at, &after);
        if (after == at) {
            if (count == 5 && strncmp(kind, "pointer_", 8) == 0) {
                count--;
                break;
            }
            return event;
        }
        at = *after == '\n' ? after + 1 : after;
    }
    double scale = graphics_canvas.place[2] / graphics_canvas.width;
    if ((strcmp(kind, "start") == 0 || strcmp(kind, "resize") == 0) && count >= 2) {
        graphics_canvas_place(values[0], values[1]);
        scale = graphics_canvas.place[2] / graphics_canvas.width;
        // The safe area (top right bottom left, logical pixels): what of
        // the canvas it covers.
        double sides[4] = {0, 0, 0, 0};
        if (count >= 6) {
            double margins[4] = {
                graphics_canvas.place[1],
                graphics_canvas.pixel_width - graphics_canvas.place[0] - graphics_canvas.place[2],
                graphics_canvas.pixel_height - graphics_canvas.place[1] - graphics_canvas.place[3],
                graphics_canvas.place[0]};
            for (int side = 0; side < 4; side++) {
                double inside = values[2 + side] * graphics_canvas.density - margins[side];
                sides[side] = inside > 0 ? ceil(inside / scale) : 0;
            }
        }
        snprintf(out, room, "%s\n%d\n%d\n%.0f\n%.0f\n%.0f\n%.0f", kind, graphics_canvas.width,
                 graphics_canvas.height, sides[0], sides[1], sides[2], sides[3]);
        return out;
    }
    if (strcmp(kind, "frame") == 0 && count >= 3) {
        snprintf(out, room, "frame\n%.17g\n%d\n%d", values[0], graphics_canvas.width,
                 graphics_canvas.height);
        return out;
    }
    if (strncmp(kind, "pointer_", 8) == 0 && count >= 2) {
        graphics_canvas_point(&values[0], &values[1]);
        // "x y button id kind dx dy": the distance in art pixels too. (The
        // kind is a word: the numbers read stop at it.)
        const char *what = at;
        const char *after_kind = strchr(at, '\n');
        if (count == 4 && after_kind != NULL) {
            char *next = NULL;
            double factor = graphics_canvas.density / scale;
            double across = strtod(after_kind + 1, &next);
            double down = *next == '\n' ? strtod(next + 1, NULL) : 0.0;
            snprintf(out, room, "%s\n%.9g\n%.9g\n%.0f\n%.0f\n%.*s\n%.9g\n%.9g", kind, values[0],
                     values[1], values[2], values[3], (int)(after_kind - what), what,
                     across * factor, down * factor);
        } else if (count >= 3) {
            snprintf(out, room, "%s\n%.9g\n%.9g\n%.0f", kind, values[0], values[1], values[2]);
        } else {
            snprintf(out, room, "%s\n%.9g\n%.9g", kind, values[0], values[1]);
        }
        return out;
    }
    if (strcmp(kind, "wheel") == 0 && count >= 4) {
        graphics_canvas_point(&values[2], &values[3]);
        double factor = graphics_canvas.density / scale;
        snprintf(out, room, "wheel\n%.9g\n%.9g\n%.9g\n%.9g", values[0] * factor,
                 values[1] * factor, values[2], values[3]);
        return out;
    }
    return event;
}

static void graphics_send(const char *given) {
    if (graphics_handler == NULL) {
        return;
    }
    char rewritten[256];
    const char *event = graphics_canvas_event(given, rewritten, sizeof rewritten);
    if (graphics_times.on) {
        // "start" and "resize": the size, then the safe area's top, right,
        // bottom and left.
        const char *line = strchr(event, '\n');
        double sizes[6] = {0};
        bool sized = strncmp(event, "start\n", 6) == 0 || strncmp(event, "resize\n", 7) == 0;
        for (int index = 0; sized && index < 6 && line != NULL; index++) {
            sizes[index] = strtod(line + 1, NULL);
            line = strchr(line + 1, '\n');
        }
        if (sized) {
            graphics_times.top = sizes[2];
            graphics_times.left = sizes[5];
        }
    }
    // A drop ("drop x y" then its files): its place in art pixels.
    char *dropped = NULL;
    if (graphics_canvas.on && strncmp(given, "drop\n", 5) == 0) {
        char *after = NULL;
        double x = strtod(given + 5, &after);
        double y = after != NULL && *after == '\n' ? strtod(after + 1, &after) : 0;
        const char *files = after != NULL && *after == '\n' ? after + 1 : "";
        graphics_canvas_point(&x, &y);
        dropped = malloc(strlen(files) + 96);
        sprintf(dropped, "drop\n%.9g\n%.9g\n%s", x, y, files);
        event = dropped;
    }
    graphics_sending++;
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
#ifndef DESTRIER_WEB
    graphics_serve();
#endif
    graphics_sending--;
    free(dropped);
}

// What the frame encoded last is made of, and shows on.
static uint64_t graphics_last = 0;

static uint64_t graphics_last_hash(double width, double height) {
    uint64_t hash = graphics_frame_hash(graphics_list, graphics_images_list, width, height);
    const double about[6] = {graphics_canvas.pixel_width, graphics_canvas.pixel_height,
                             graphics_canvas.place[0],    graphics_canvas.place[1],
                             graphics_canvas.place[2],    graphics_canvas.place[3]};
    hash = graphics_numbers_hash(about, 6, hash);
    for (const char *at = graphics_times.text; graphics_times.on && *at != '\0'; at++) {
        hash = graphics_mix(hash, (uint64_t)(unsigned char)*at);
    }
    return hash;
}

// Encodes the app's last frame, unless it is the one encoded before and
// `again` is false: then it gives false, and there is nothing to draw.
static bool graphics_encode_last(double width, double height, bool again) {
    // Pixels for each logical one (an app with a canvas has one of its own
    // pixels for each).
    graphics_density = graphics_canvas.on                                   ? 1.0
                       : graphics_canvas.pixel_width > 0.0 && width > 0.0
                           ? graphics_canvas.pixel_width / width
                           : 1.0;
    if (graphics_canvas.on) {
        width = graphics_canvas.width;
        height = graphics_canvas.height;
    }
    if (graphics_list == NULL) {
        graphics_frame_reset(&graphics_frame);
        graphics_segment(&graphics_frame, 0, 0, graphics_view(&graphics_frame));
        return true;
    }
    int32_t generation = graphics_atlas.generation;
    uint64_t asked = graphics_last_hash(width, height);
    if (!again && graphics_last == asked) {
        return false;
    }
    graphics_encode(&graphics_frame, (const double *)graphics_list->data, graphics_list->length,
                    width, height);
    if (graphics_frame.problem != NULL) {
        fprintf(stderr, "graphics: %s\n", graphics_frame.problem);
    }
    // (Again when the atlas started over meanwhile.)
    graphics_last =
        generation == graphics_atlas.generation ? asked : graphics_last_hash(width, height);
    return true;
}

// What `App.start()` gives: the window's title, its size in logical pixels,
// whether the app wants an event every frame, whether it takes the back
// button (`on_back`), its canvas (width and height in art pixels, 0 for
// none; whole scales only, 1 or 0; the border's color, r g b; grown or
// not), whether it wants gamepads, and changes of the device's preferences,
// the most pixels it draws for each logical one (0 for all there are), and
// whether it shows how long its frames take, one per line.
typedef struct GraphicsSettings {
    char title[256];
    int width;
    int height;
    int frames;
    int back;
    int gamepads;  // the app has `on_gamepad`
    int preferences;  // the app has `on_preferences`
    double ratio;     // `max_pixel_ratio`, 0 for none
} GraphicsSettings;

static GraphicsSettings graphics_settings_read(String *text) {
    GraphicsSettings settings = {"Destrier", 800, 600, 0, 0, 0, 0, 0};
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
        } else if (index == 4) {
            settings.back = atoi(line);
        } else if (index == 5) {
            graphics_canvas.width = atoi(line);
        } else if (index == 6) {
            graphics_canvas.height = atoi(line);
        } else if (index == 7) {
            graphics_canvas.whole = atoi(line) != 0;
        } else if (index >= 8 && index <= 10) {
            graphics_canvas.border[index - 8] = (float)strtod(line, NULL);
        } else if (index == 11) {
            graphics_canvas.grow = atoi(line) != 0;
        } else if (index == 12) {
            settings.gamepads = atoi(line);
        } else if (index == 13) {
            settings.preferences = atoi(line);
        } else if (index == 14) {
            settings.ratio = fmax(strtod(line, NULL), 0.0);
        } else if (index == 15) {
            graphics_times.on = atoi(line) != 0;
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
    graphics_canvas.on = graphics_canvas.width > 0 && graphics_canvas.height > 0;
    graphics_canvas.least_width = graphics_canvas.width;
    graphics_canvas.least_height = graphics_canvas.height;
    graphics_canvas.border[3] = 1.0f;
    if (graphics_canvas.on) {
        graphics_canvas_place(settings.width, settings.height);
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

// The app's settings as text (the lines `start` gave), or "" when the
// program started no app.
__attribute__((export_name("destrier_graphics_settings"))) const char *
destrier_graphics_settings(void) {
    static char text[512];
    if (!graphics_started) {
        return "";
    }
    snprintf(text, sizeof text,
             "%s\n%d\n%d\n%d\n%d\n%d\n%d\n%d\n%.9g\n%.9g\n%.9g\n%d\n%d\n%.9g\n%d",
             graphics_web_settings.title, graphics_web_settings.width,
             graphics_web_settings.height, graphics_web_settings.frames,
             graphics_web_settings.back, graphics_canvas.on ? graphics_canvas.width : 0,
             graphics_canvas.on ? graphics_canvas.height : 0, graphics_canvas.whole ? 1 : 0,
             graphics_canvas.border[0], graphics_canvas.border[1], graphics_canvas.border[2],
             graphics_canvas.grow ? 1 : 0, graphics_web_settings.gamepads ? 1 : 0,
             graphics_web_settings.ratio, graphics_times.on ? 1 : 0);
    return text;
}

// The page's canvas is `width` by `height` device pixels (told before each
// "start" or "resize" event).
__attribute__((export_name("destrier_graphics_set_pixels"))) void
destrier_graphics_set_pixels(double width, double height) {
    graphics_canvas.pixel_width = width;
    graphics_canvas.pixel_height = height;
}

// Where the app's canvas of fixed size goes in the page's canvas: left,
// top, width, height, in device pixels; then its size now, in art pixels.
__attribute__((export_name("destrier_graphics_canvas_place"))) double *
destrier_graphics_canvas_place(void) {
    static double place[6];
    memcpy(place, graphics_canvas.place, sizeof graphics_canvas.place);
    place[4] = graphics_canvas.width;
    place[5] = graphics_canvas.height;
    return place;
}

// Answers the event in `bytes` (from `destrier_page_buffer`, freed here), and
// encodes the frame for a canvas of `width` by `height` logical pixels. Gives
// the number of segments (or -1 for a malformed frame, -2 when the frame is
// the one encoded before).
__attribute__((export_name("destrier_graphics_event"))) int32_t
destrier_graphics_event(char *bytes, int32_t length, double width, double height) {
    char *event = malloc((size_t)length + 1);
    memcpy(event, bytes, (size_t)length);
    event[length] = '\0';
    free(bytes);
    graphics_send(event);
    free(event);
    fflush(stderr);
    if (!graphics_encode_last(width, height, false)) {
        return -2;
    }
    return graphics_frame.problem != NULL ? -1 : (int32_t)graphics_frame.segment_count;
}

// For `App.frame_times`: a frame was shown at `now`, after `work`
// milliseconds of the program and the drawing.
__attribute__((export_name("destrier_graphics_timed"))) void
destrier_graphics_timed(double now, double work) {
    graphics_timed(now, work);
}

__attribute__((export_name("destrier_graphics_vertices"))) float *destrier_graphics_vertices(void) {
    return graphics_frame.vertices;
}

__attribute__((export_name("destrier_graphics_vertex_count"))) int32_t
destrier_graphics_vertex_count(void) {
    return (int32_t)graphics_frame.vertex_count;
}

// The copies of shapes the frame draws (GRAPHICS_COPY_FLOATS floats each).
__attribute__((export_name("destrier_graphics_copies"))) float *destrier_graphics_copies(void) {
    return graphics_frame.copies;
}

__attribute__((export_name("destrier_graphics_copy_count"))) int32_t
destrier_graphics_copy_count(void) {
    return (int32_t)graphics_frame.copy_count;
}

// The rest of what the frame draws, by number (0 its quads, 1 the corners and
// 2 the indices of its own shapes, 3 where its joints are, 4 the corners and
// 5 the indices of the shapes kept, 6 and 7 the same of the parts that
// follow joints): where it is, and how many numbers it has.
__attribute__((export_name("destrier_graphics_part"))) const void *
destrier_graphics_part(int32_t part) {
    const void *parts[] = {graphics_frame.quads,    graphics_frame.loose,
                           graphics_frame.loose_indices, graphics_frame.joints,
                           graphics_shapes.corners, graphics_shapes.indices,
                           graphics_skins.corners,  graphics_skins.indices};
    return parts[part];
}

__attribute__((export_name("destrier_graphics_part_length"))) int32_t
destrier_graphics_part_length(int32_t part) {
    const size_t lengths[] = {graphics_frame.quad_count * GRAPHICS_QUAD_FLOATS,
                              graphics_frame.loose_count * GRAPHICS_CORNER_FLOATS,
                              graphics_frame.loose_index_count,
                              graphics_frame.joint_count * GRAPHICS_JOINT_FLOATS,
                              graphics_shapes.count * GRAPHICS_CORNER_FLOATS,
                              graphics_shapes.index_count,
                              graphics_skins.count * GRAPHICS_SKIN_FLOATS,
                              graphics_skins.index_count};
    return (int32_t)lengths[part];
}

// The generation of the shapes kept: the ones already there change only with
// it.
__attribute__((export_name("destrier_graphics_shape_generation"))) int32_t
destrier_graphics_shape_generation(void) {
    return graphics_shapes.generation;
}

// What the frame's shadow map holds, as a number telling maps apart, or 0
// when it must be drawn whatever it is.
__attribute__((export_name("destrier_graphics_shadow_map"))) double
destrier_graphics_shadow_map(void) {
    return graphics_frame.shadowed == 1 && graphics_frame.shadow_map != 0
               ? graphics_hash_number(graphics_frame.shadow_map)
               : 0;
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

// The atlas's layers, and the pixels of one (GRAPHICS_ATLAS squared, RGBA).
__attribute__((export_name("destrier_graphics_atlas_layers"))) int32_t
destrier_graphics_atlas_layers(void) {
    return graphics_atlas.layer_count;
}

__attribute__((export_name("destrier_graphics_atlas"))) unsigned char *
destrier_graphics_atlas(int32_t layer) {
    return graphics_atlas.layers[layer].pixels;
}

// The rows of a layer of the atlas that hold something.
__attribute__((export_name("destrier_graphics_atlas_rows"))) int32_t
destrier_graphics_atlas_rows(int32_t layer) {
    return graphics_atlas_rows(layer);
}

// The page says which frame the drawing it asks for next shows (the number
// `destrier_graphics_drawn` gave for it, 0 for none), and how many device
// pixels it has for each logical one.
__attribute__((export_name("destrier_graphics_known"))) void
destrier_graphics_known(double frame, double density) {
    graphics_known = frame;
    graphics_density = density > 0.0 ? density : 1.0;
}

__attribute__((export_name("destrier_graphics_drawn"))) double destrier_graphics_drawn(void) {
    return graphics_drawn;
}

// The rows of a layer of the atlas changed since the last call, as top *
// 65536 + bottom (bottom excluded), or 0 when none did; the page copies them
// to its texture.
__attribute__((export_name("destrier_graphics_atlas_changed"))) int32_t
destrier_graphics_atlas_changed(int32_t layer) {
    int32_t top = graphics_atlas.layers[layer].dirty_top;
    int32_t bottom = graphics_atlas.layers[layer].dirty_bottom;
    graphics_atlas.layers[layer].dirty_top = GRAPHICS_ATLAS;
    graphics_atlas.layers[layer].dirty_bottom = 0;
    return bottom > top ? top * 65536 + bottom : 0;
}

// The title the last frame gave, or "" when it gave none.
__attribute__((export_name("destrier_graphics_title"))) const char *destrier_graphics_title(void) {
    return graphics_frame.titled ? graphics_frame.title : "";
}

// The requests gathered since the last call (see `graphics_requests_text`),
// and how many bytes they take; the page does them, then calls
// `destrier_graphics_requests_done`.
__attribute__((export_name("destrier_graphics_requests_text"))) const char *
destrier_graphics_requests_text(void) {
    return graphics_requests_text != NULL ? graphics_requests_text : "";
}

__attribute__((export_name("destrier_graphics_requests_length"))) int32_t
destrier_graphics_requests_length(void) {
    return (int32_t)graphics_requests_length;
}

__attribute__((export_name("destrier_graphics_requests_done"))) void
destrier_graphics_requests_done(void) {
    graphics_requests_length = 0;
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
        uint64_t touch, finger;
        float x, y, moved_x, moved_y, pressure;
        uint32_t window;
    } finger;
    struct {
        uint32_t type, reserved;
        uint64_t timestamp;
        uint32_t window;
        const char *text;
    } text;
    struct {
        uint32_t type, reserved;
        uint64_t timestamp;
        uint32_t window;
        const char *text;
        int32_t start, length;
    } editing;
    struct {
        uint32_t type, reserved;
        uint64_t timestamp;
        uint32_t window, which;
        float x, y;
        uint32_t direction;
        float mouse_x, mouse_y;
    } wheel;
    struct {
        uint32_t type, reserved;
        uint64_t timestamp;
        uint32_t window;
        int32_t first, second;
    } window;
    struct {
        uint32_t type, reserved;
        uint64_t timestamp;
        uint32_t which;
        uint8_t axis, padding[3];
        int16_t value;
        uint16_t more_padding;
    } pad_axis;
    struct {
        uint32_t type, reserved;
        uint64_t timestamp;
        uint32_t which;
        uint8_t button;
        bool down;
    } pad_button;
    struct {
        uint32_t type, reserved;
        uint64_t timestamp;
        uint32_t which;
    } pad_device;
    struct {
        uint32_t type, reserved;
        uint64_t timestamp;
        uint32_t window;
        float x, y;
        const char *source, *data;
    } drop;
    uint8_t padding[128];
} SDLEvent;

enum {
    SDL_INIT_VIDEO_FLAG = 0x20,
    SDL_WINDOW_RESIZABLE_FLAG = 0x20,
    SDL_WINDOW_HIGH_PIXEL_DENSITY_FLAG = 0x2000,
    SDL_EVENT_QUIT_TYPE = 0x100,
    // A phone's app about to go away: handled at once, in an event watch,
    // as the system may stop the app soon after (graphics_watch).
    SDL_EVENT_WILL_ENTER_BACKGROUND_TYPE = 0x103,
    // A phone's app going away (its surface is lost) and coming back.
    SDL_EVENT_DID_ENTER_BACKGROUND_TYPE = 0x104,
    SDL_EVENT_DID_ENTER_FOREGROUND_TYPE = 0x106,
    SDL_EVENT_WINDOW_RESIZED_TYPE = 0x206,
    SDL_EVENT_WINDOW_PIXEL_SIZE_CHANGED_TYPE = 0x207,
    SDL_EVENT_WINDOW_MINIMIZED_TYPE = 0x209,
    SDL_EVENT_WINDOW_RESTORED_TYPE = 0x20B,
    SDL_EVENT_WINDOW_FOCUS_GAINED_TYPE = 0x20E,
    SDL_EVENT_WINDOW_FOCUS_LOST_TYPE = 0x20F,
    SDL_EVENT_WINDOW_CLOSE_REQUESTED_TYPE = 0x210,
    // The part of the window the system does not draw over changed.
    SDL_EVENT_WINDOW_SAFE_AREA_CHANGED_TYPE = 0x215,
    SDL_EVENT_WINDOW_ENTER_FULLSCREEN_TYPE = 0x217,
    SDL_EVENT_WINDOW_LEAVE_FULLSCREEN_TYPE = 0x218,
    SDL_EVENT_KEY_DOWN_TYPE = 0x300,
    SDL_EVENT_KEY_UP_TYPE = 0x301,
    SDL_EVENT_TEXT_EDITING_TYPE = 0x302,
    SDL_EVENT_TEXT_INPUT_TYPE = 0x303,
    SDL_EVENT_MOUSE_MOTION_TYPE = 0x400,
    SDL_EVENT_MOUSE_BUTTON_DOWN_TYPE = 0x401,
    SDL_EVENT_MOUSE_BUTTON_UP_TYPE = 0x402,
    SDL_EVENT_MOUSE_WHEEL_TYPE = 0x403,
    // A finger on a touch screen (`x` and `y` from 0 to 1 of the window).
    SDL_EVENT_FINGER_DOWN_TYPE = 0x700,
    SDL_EVENT_FINGER_UP_TYPE = 0x701,
    SDL_EVENT_FINGER_MOTION_TYPE = 0x702,
    SDL_EVENT_FINGER_CANCELED_TYPE = 0x703,
    SDL_EVENT_GAMEPAD_AXIS_MOTION_TYPE = 0x650,
    SDL_EVENT_GAMEPAD_BUTTON_DOWN_TYPE = 0x651,
    SDL_EVENT_GAMEPAD_BUTTON_UP_TYPE = 0x652,
    SDL_EVENT_GAMEPAD_ADDED_TYPE = 0x653,
    SDL_EVENT_GAMEPAD_REMOVED_TYPE = 0x654,
    // Files dropped on the window: a begin, a file each, then complete
    // (where they were let go).
    SDL_EVENT_DROP_FILE_TYPE = 0x1000,
    SDL_EVENT_DROP_BEGIN_TYPE = 0x1002,
    SDL_EVENT_DROP_COMPLETE_TYPE = 0x1003,
    SDL_EVENT_DROP_POSITION_TYPE = 0x1004,
    // Pushed by the runtime itself to wake the loop: answers from other
    // threads wait (graphics_answer_later).
    SDL_EVENT_USER_TYPE = 0x8000,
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
    bool (*WaitEventTimeout)(SDLEvent *event, int32_t milliseconds);
    SDLPropertiesID (*GetWindowProperties)(SDLWindow *window);
    void *(*GetPointerProperty)(SDLPropertiesID properties, const char *name, void *otherwise);
    int64_t (*GetNumberProperty)(SDLPropertiesID properties, const char *name, int64_t otherwise);
    const char *(*GetCurrentVideoDriver)(void);
    const char *(*GetKeyName)(uint32_t key);
    bool (*SetWindowTitle)(SDLWindow *window, const char *title);
    uint64_t (*GetTicksNS)(void);
    void (*DelayNS)(uint64_t nanoseconds);
    bool (*StartTextInput)(SDLWindow *window);
    bool (*SetClipboardText)(const char *text);
    char *(*GetClipboardText)(void);
    void (*free)(void *memory);
    void *(*Metal_CreateView)(SDLWindow *window);
    void *(*Metal_GetLayer)(void *view);
    bool (*SetTextInputArea)(SDLWindow *window, const int *rect, int cursor);
    void *(*CreateSurfaceFrom)(int width, int height, uint32_t format, void *pixels, int pitch);
    void (*DestroySurface)(void *surface);
    bool (*SetWindowIcon)(SDLWindow *window, void *surface);
    bool (*ShowWindow)(SDLWindow *window);
    uint32_t (*GetWindowID)(SDLWindow *window);
    // On phones: the on-screen keyboard follows the focused text field, and
    // links open in the system's browser.
    bool (*StopTextInput)(SDLWindow *window);
    bool (*OpenURL)(const char *url);
    int (*GetTouchDeviceType)(uint64_t touch);
    bool (*SetWindowFullscreen)(SDLWindow *window, bool on);
    bool (*SetWindowRelativeMouseMode)(SDLWindow *window, bool on);
    // The part of the window the system leaves free (a phone's notch, its
    // bars): x, y, width, height.
    bool (*GetWindowSafeArea)(SDLWindow *window, int *rect);
    float (*GetWindowDisplayScale)(SDLWindow *window);
    bool (*AddEventWatch)(bool (*watch)(void *data, SDLEvent *event), void *data);
    bool (*PushEvent)(SDLEvent *event);
    // On Android: the activity, and the thread's JNI environment.
    void *(*GetAndroidJNIEnv)(void);
    void *(*GetAndroidActivity)(void);
    // Gamepads (`on_gamepad`, `rumble`).
    bool (*InitSubSystem)(uint32_t flags);
    void *(*OpenGamepad)(uint32_t instance);
    void (*CloseGamepad)(void *gamepad);
    const char *(*GetGamepadName)(void *gamepad);
    bool (*RumbleGamepad)(void *gamepad, uint16_t low, uint16_t high, uint32_t milliseconds);
    // The system's file dialogs (`open_files`, `save_file`): the callback
    // gets the paths chosen (none: cancelled; NULL: failed).
    void (*ShowOpenFileDialog)(void (*done)(void *data, const char *const *files, int filter),
                               void *data, SDLWindow *window, const void *filters, int count,
                               const char *start, bool many);
    void (*ShowSaveFileDialog)(void (*done)(void *data, const char *const *files, int filter),
                               void *data, SDLWindow *window, const void *filters, int count,
                               const char *start);
} sdl;

// Whether the app runs on a phone (Android, iOS): one full-screen window,
// a keyboard on the screen, and a surface lost while the app is away.
#if defined(__ANDROID__) || (defined(__APPLE__) && defined(DESTRIER_IOS))
static const bool graphics_phone = true;
#else
static const bool graphics_phone = false;
#endif

// The window, once open (for the input methods' area).
static SDLWindow *graphics_window = NULL;

// SDL's units for each logical pixel. On Android SDL measures a window, and
// places the pointer in it, in the screen's own pixels: the screen's density
// (2.625 for 420 dots per inch) makes them logical ones. Elsewhere SDL's
// units are the logical pixels.
static double graphics_window_scale(SDLWindow *window) {
#ifdef __ANDROID__
    if (window != NULL && sdl.GetWindowDisplayScale != NULL) {
        double scale = sdl.GetWindowDisplayScale(window);
        return scale > 0.0 ? scale : 1.0;
    }
#else
    (void)window;
#endif
    return 1.0;
}

// The window's size in logical pixels.
static void graphics_window_size(SDLWindow *window, int *width, int *height) {
    sdl.GetWindowSize(window, width, height);
    double scale = graphics_window_scale(window);
    *width = (int)lround(*width / scale);
    *height = (int)lround(*height / scale);
}

// Puts an event's place in the window in logical pixels. (A finger's is a
// share of the window.)
static void graphics_scale_event(SDLWindow *window, SDLEvent *event) {
    float scale = (float)graphics_window_scale(window);
    if (scale == 1.0f) {
        return;
    }
    switch (event->type) {
    case SDL_EVENT_MOUSE_MOTION_TYPE:
        event->motion.x /= scale;
        event->motion.y /= scale;
        event->motion.moved_x /= scale;
        event->motion.moved_y /= scale;
        break;
    case SDL_EVENT_MOUSE_BUTTON_DOWN_TYPE:
    case SDL_EVENT_MOUSE_BUTTON_UP_TYPE:
        event->button.x /= scale;
        event->button.y /= scale;
        break;
    case SDL_EVENT_MOUSE_WHEEL_TYPE:
        event->wheel.mouse_x /= scale;
        event->wheel.mouse_y /= scale;
        break;
    case SDL_EVENT_DROP_POSITION_TYPE:
    case SDL_EVENT_DROP_COMPLETE_TYPE:
        event->drop.x /= scale;
        event->drop.y /= scale;
        break;
    default:
        break;
    }
}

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
    X(SurfaceRelease)                         \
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
    X(RenderPassEncoderSetIndexBuffer)        \
    X(RenderPassEncoderDrawIndexed)           \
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
    X(RenderPassEncoderSetScissorRect)        \
    X(RenderPassEncoderSetViewport)           \
    X(BindGroupRelease)

static struct {
    const char *problem;
#define GRAPHICS_WGPU_SLOT(name) WGPUProc##name name;
    GRAPHICS_WGPU_FUNCTIONS(GRAPHICS_WGPU_SLOT)
#undef GRAPHICS_WGPU_SLOT
} wgpu;

// Opens the first of `names` that loads: first in the folders listed in
// DESTRIER_GRAPHICS_LIBRARIES (separated by `:`), then beside the program
// (and in its app bundle's Frameworks on macOS), then where the system looks.
static void *graphics_open(const char *const *names) {
    char path[4096];
    char folders[4096] = "";
    const char *listed = getenv("DESTRIER_GRAPHICS_LIBRARIES");
    if (listed != NULL) {
        snprintf(folders, sizeof folders, "%s", listed);
    }
    program_library_folders(folders, sizeof folders);
    for (const char *const *name = names; *name != NULL; name++) {
        const char *folder = folders;
        while (*folder != '\0') {
            const char *end = strchr(folder, DESTRIER_LIST_SEPARATOR[0]);
            size_t length = end != NULL ? (size_t)(end - folder) : strlen(folder);
            if (length > 0) {
                snprintf(path, sizeof path, "%.*s/%s", (int)length, folder, *name);
                void *library = dlopen(path, RTLD_NOW | RTLD_LOCAL);
                if (library != NULL) {
                    return library;
                }
            }
            folder += length;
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

static void graphics_load_sdl(void) {
    static const char *const names[] = {"libSDL3.so.0", "libSDL3.so", "libSDL3.0.dylib",
                                        "libSDL3.dylib", "SDL3.dll", "SDL3.framework/SDL3", NULL};
    void *library = graphics_open(names);
    if (library == NULL) {
        sdl.problem = "graphics: cannot load SDL3 (libSDL3): install it" DESTRIER_BREW("sdl3") ", or set "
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
    GRAPHICS_SDL(WaitEventTimeout, "WaitEventTimeout")
    GRAPHICS_SDL(GetWindowProperties, "GetWindowProperties")
    GRAPHICS_SDL(GetPointerProperty, "GetPointerProperty")
    GRAPHICS_SDL(GetNumberProperty, "GetNumberProperty")
    GRAPHICS_SDL(GetCurrentVideoDriver, "GetCurrentVideoDriver")
    GRAPHICS_SDL(GetKeyName, "GetKeyName")
    GRAPHICS_SDL(SetWindowTitle, "SetWindowTitle")
    GRAPHICS_SDL(GetTicksNS, "GetTicksNS")
    GRAPHICS_SDL(StartTextInput, "StartTextInput")
    GRAPHICS_SDL(SetClipboardText, "SetClipboardText")
    GRAPHICS_SDL(GetClipboardText, "GetClipboardText")
    GRAPHICS_SDL(free, "free")
#undef GRAPHICS_SDL
    // Only on macOS.
    *(void **)&sdl.Metal_CreateView = dlsym(library, "SDL_Metal_CreateView");
    *(void **)&sdl.Metal_GetLayer = dlsym(library, "SDL_Metal_GetLayer");
    *(void **)&sdl.SetTextInputArea = dlsym(library, "SDL_SetTextInputArea");
    *(void **)&sdl.CreateSurfaceFrom = dlsym(library, "SDL_CreateSurfaceFrom");
    *(void **)&sdl.DestroySurface = dlsym(library, "SDL_DestroySurface");
    *(void **)&sdl.SetWindowIcon = dlsym(library, "SDL_SetWindowIcon");
    *(void **)&sdl.ShowWindow = dlsym(library, "SDL_ShowWindow");
    *(void **)&sdl.GetWindowID = dlsym(library, "SDL_GetWindowID");
    *(void **)&sdl.StopTextInput = dlsym(library, "SDL_StopTextInput");
    *(void **)&sdl.OpenURL = dlsym(library, "SDL_OpenURL");
    *(void **)&sdl.GetTouchDeviceType = dlsym(library, "SDL_GetTouchDeviceType");
    *(void **)&sdl.SetWindowFullscreen = dlsym(library, "SDL_SetWindowFullscreen");
    *(void **)&sdl.SetWindowRelativeMouseMode =
        dlsym(library, "SDL_SetWindowRelativeMouseMode");
    *(void **)&sdl.GetWindowSafeArea = dlsym(library, "SDL_GetWindowSafeArea");
    *(void **)&sdl.GetWindowDisplayScale = dlsym(library, "SDL_GetWindowDisplayScale");
    *(void **)&sdl.AddEventWatch = dlsym(library, "SDL_AddEventWatch");
    *(void **)&sdl.DelayNS = dlsym(library, "SDL_DelayNS");
    *(void **)&sdl.PushEvent = dlsym(library, "SDL_PushEvent");
    *(void **)&sdl.GetAndroidJNIEnv = dlsym(library, "SDL_GetAndroidJNIEnv");
    *(void **)&sdl.GetAndroidActivity = dlsym(library, "SDL_GetAndroidActivity");
    *(void **)&sdl.InitSubSystem = dlsym(library, "SDL_InitSubSystem");
    *(void **)&sdl.OpenGamepad = dlsym(library, "SDL_OpenGamepad");
    *(void **)&sdl.CloseGamepad = dlsym(library, "SDL_CloseGamepad");
    *(void **)&sdl.GetGamepadName = dlsym(library, "SDL_GetGamepadName");
    *(void **)&sdl.RumbleGamepad = dlsym(library, "SDL_RumbleGamepad");
    *(void **)&sdl.ShowOpenFileDialog = dlsym(library, "SDL_ShowOpenFileDialog");
    *(void **)&sdl.ShowSaveFileDialog = dlsym(library, "SDL_ShowSaveFileDialog");
}

static void graphics_load_wgpu(void) {
    static const char *const names[] = {"libwgpu_native.so", "libwgpu_native.dylib",
                                        "wgpu_native.dll", "wgpu_native.framework/wgpu_native",
                                        NULL};
    void *library = graphics_open(names);
    if (library == NULL) {
        wgpu.problem = "graphics: cannot load wgpu-native (libwgpu_native): install it"
                       DESTRIER_BREW("wgpu-native") ", or set "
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

// A buffer of the GPU's, and how many bytes it has room for.
typedef struct GraphicsBuffer {
    WGPUBuffer buffer;
    uint64_t size;
} GraphicsBuffer;

// Shapes in the GPU's memory: their corners and their indices, as far as it
// has them of a generation.
typedef struct GraphicsStore {
    GraphicsBuffer corners, indices;
    size_t corner_count, index_count;
    int32_t generation;
} GraphicsStore;

// The vertex shaders, by where what is drawn is.
enum {
    GRAPHICS_DRAW_VERTICES,
    GRAPHICS_DRAW_QUADS,
    GRAPHICS_DRAW_COPIES,
    GRAPHICS_DRAW_SKINS,
    GRAPHICS_DRAWS,
};

static int graphics_draw_of(const GraphicsSegment *segment) {
    return segment->copies == 0                        ? GRAPHICS_DRAW_VERTICES
           : segment->source == GRAPHICS_FROM_QUADS ? GRAPHICS_DRAW_QUADS
           : segment->source == GRAPHICS_FROM_SKINS ? GRAPHICS_DRAW_SKINS
                                                    : GRAPHICS_DRAW_COPIES;
}

// The GPU's state: one device, a pipeline for each way of drawing (made when
// first needed), the vertex buffer, the scenes' uniforms, the atlas, and the
// textures drawn into (4x multisampled, with depth).
static struct {
    WGPUInstance instance;
    WGPUAdapter adapter;
    WGPUDevice device;
    WGPUQueue queue;
    WGPUSurface surface;  // NULL when drawing off screen
    WGPUTextureFormat format;
    WGPUBindGroupLayout bindings;
    WGPUShaderModule shader;
    WGPUPipelineLayout layout;
    WGPURenderPipeline kinds[GRAPHICS_DRAWS][GRAPHICS_KINDS];
    // The frame's own.
    GraphicsBuffer vertices, quads, copies, uniforms, joints;
    // The shapes kept, those of the frame alone, and the parts of models that
    // follow joints.
    GraphicsStore shapes, loose, skins;
    WGPUTexture atlas;
    WGPUTextureView atlas_view;
    int32_t atlas_layers;
    WGPUSampler sampler;
    WGPUBindGroup group;     // the uniforms, the atlas, the shadow map and their samplers
    // The shadow map (one texel until a scene wants shadows), and what draws
    // into it.
    WGPUTexture shadow_map;
    WGPUTextureView shadow_view;
    WGPUSampler shadow_sampler;
    WGPUBindGroupLayout shadow_bindings;
    WGPURenderPipeline shadow_pipelines[GRAPHICS_DRAWS];
    WGPUBindGroup shadow_group;  // the uniforms and the joints
    uint64_t shadow_held;        // what the map holds (`GraphicsFrame.shadow_map`), or 0
    uint32_t width, height;  // in pixels
    WGPUTexture color;       // multisampled
    WGPUTexture depth;
    WGPUTexture target;      // off screen only
    // An app that limits its resolution (`max_pixel_ratio`) is drawn on
    // `small`, this share of the size (0 or 1: all of it), then shown in the
    // window, smoothed.
    double share;
    uint32_t small_width, small_height;
    WGPUTexture small;
    WGPURenderPipeline smooth_blit;
    // An app with a canvas of fixed size: its pipelines (one sample), the
    // canvas and its depth, and what shows it scaled in the window.
    WGPURenderPipeline art_kinds[GRAPHICS_DRAWS][GRAPHICS_KINDS];
    WGPUTexture art;
    WGPUTextureView art_view;
    WGPUTexture art_depth;
    uint32_t art_width, art_height;  // the size the canvas's textures have
    WGPURenderPipeline blit;
    WGPUBindGroupLayout blit_bindings;
    WGPUBindGroup blit_group;   // shows `art`, or `small`
} gpu;

#define GRAPHICS_SAMPLES 4

// The shaders, the same as in destrier.js. A vertex is already in clip
// space; 3D ones are lit here by their scene's lights (Blinn-Phong, or by
// metalness and roughness), in the shadow of what the main one meets first,
// and fade into the fog.
static const char graphics_shader[] =
    "// (A letter's edge is measured after a test on what a whole triangle shares:\n"
    "// the four pixels measured together always took the same way.)\n"
    "diagnostic(off, derivative_uniformity);\n"
    "struct Light { position: vec4f, color: vec4f }\n"
    "struct View {\n"
    "    eye: vec4f, ambient: vec4f, lights: array<Light, 8>,\n"
    "    ground: vec4f, fog: vec4f, shade: vec4f, shadow: mat4x4f, cones: array<vec4f, 8>,\n"
    "    camera: mat4x4f,\n"
    "}\n"
    "@group(0) @binding(0) var<uniform> scene: View;\n"
    "@group(0) @binding(1) var atlas: texture_2d_array<f32>;\n"
    "@group(0) @binding(2) var atlas_sampler: sampler;\n"
    "@group(0) @binding(3) var shadow_map: texture_depth_2d;\n"
    "@group(0) @binding(4) var shadow_sampler: sampler_comparison;\n"
    "@group(0) @binding(5) var<storage, read> joints: array<vec4f>;\n"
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
    "// The corner of a quad: left top, right top, left bottom, and the other half.\n"
    "fn quad_corner(index: u32) -> vec2f {\n"
    "    return vec2f(f32(index == 1u || index > 3u), f32(index == 2u || index == 3u || index == 5u));\n"
    "}\n"
    "@vertex fn quad_vertex(@builtin(vertex_index) index: u32, @location(0) sides: vec4f,\n"
    "        @location(1) rest: vec4f, @location(2) color: vec4f,\n"
    "        @location(3) about: vec4f) -> Out {\n"
    "    let corner = quad_corner(index);\n"
    "    var out: Out;\n"
    "    out.position = vec4f(sides.xy + sides.zw * corner.x + rest.xy * corner.y, 0.0, 1.0);\n"
    "    out.color = color;\n"
    "    if (rest.z == 5.0) {\n"
    "        out.surface = vec4f((corner * 2.0 - 1.0) * (about.xy + about.w), rest.z, 1.0);\n"
    "        out.normal = vec4f(about.xyz, rest.w);\n"
    "    } else {\n"
    "        out.surface = vec4f(mix(about.xy, about.zw, corner), rest.z, 1.0);\n"
    "    }\n"
    "    return out;\n"
    "}\n"
    "struct Copy {\n"
    "    @location(3) across: vec4f, @location(4) up: vec4f, @location(5) toward: vec4f,\n"
    "    @location(6) stretch: vec4f, @location(7) color: vec4f, @location(8) image: vec4f,\n"
    "    @location(9) light: vec4f,\n"
    "}\n"
    "fn copied(at: vec4f, normal: vec3f, place: vec2f, copy: Copy) -> Out {\n"
    "    let near = vec3f(dot(copy.across, at), dot(copy.up, at), dot(copy.toward, at));\n"
    "    var out: Out;\n"
    "    out.position = scene.camera * vec4f(near, 1.0);\n"
    "    out.color = copy.color;\n"
    "    out.surface = vec4f(copy.image.xy + place * copy.image.zw, copy.stretch.w, copy.light.x);\n"
    "    out.normal = vec4f(dot(copy.across.xyz, normal), dot(copy.up.xyz, normal),\n"
    "        dot(copy.toward.xyz, normal), copy.light.y);\n"
    "    out.world = vec4f(near + scene.eye.xyz, copy.light.z);\n"
    "    return out;\n"
    "}\n"
    "@vertex fn copy_vertex(@location(0) corner: vec3f, @location(1) normal: vec3f,\n"
    "        @location(2) place: vec2f, copy: Copy) -> Out {\n"
    "    return copied(vec4f(corner * copy.stretch.xyz, 1.0), normal, place, copy);\n"
    "}\n"
    "// Where the joints a corner follows take it: three rows of a matrix.\n"
    "fn joined(first: f32, follows: vec4f, shares: vec4f) -> array<vec4f, 3> {\n"
    "    var rows: array<vec4f, 3>;\n"
    "    for (var each = 0; each < 4; each++) {\n"
    "        let at = u32(first + follows[each]) * 3u;\n"
    "        for (var row = 0u; row < 3u; row++) {\n"
    "            rows[row] += joints[at + row] * shares[each];\n"
    "        }\n"
    "    }\n"
    "    return rows;\n"
    "}\n"
    "@vertex fn skin_vertex(@location(0) corner: vec3f, @location(1) normal: vec3f,\n"
    "        @location(2) place: vec2f, copy: Copy, @location(10) follows: vec4f,\n"
    "        @location(11) shares: vec4f) -> Out {\n"
    "    let rows = joined(copy.light.w, follows, shares);\n"
    "    let at = vec4f(corner, 1.0);\n"
    "    let turned = vec3f(dot(cross(rows[1].xyz, rows[2].xyz), normal),\n"
    "        dot(cross(rows[2].xyz, rows[0].xyz), normal),\n"
    "        dot(cross(rows[0].xyz, rows[1].xyz), normal));\n"
    "    return copied(vec4f(dot(rows[0], at), dot(rows[1], at), dot(rows[2], at), 1.0),\n"
    "        turned / max(length(turned), 1e-12), place, copy);\n"
    "}\n"
    "// How much of the main light reaches a point: the shadow map around it,\n"
    "// nine times smoothed.\n"
    "fn main_light(world: vec3f, normal: vec3f) -> f32 {\n"
    "    if (scene.shade.y < 0.5) {\n"
    "        return 1.0;\n"
    "    }\n"
    "    let at = scene.shadow * vec4f(world + normal * scene.shade.z, 1.0);\n"
    "    let edge = max(abs(at.x), abs(at.y));\n"
    "    if (edge > 1.0 || at.z < 0.0 || at.z > 1.0) {\n"
    "        return 1.0;\n"
    "    }\n"
    "    let place = vec2f(at.x * 0.5 + 0.5, 0.5 - at.y * 0.5);\n"
    "    var sum = 0.0;\n"
    "    for (var x = -1; x <= 1; x++) {\n"
    "        for (var y = -1; y <= 1; y++) {\n"
    "            let near = place + vec2f(f32(x), f32(y)) * scene.shade.w * 1.5;\n"
    "            sum += textureSampleCompareLevel(shadow_map, shadow_sampler, near, at.z);\n"
    "        }\n"
    "    }\n"
    "    return mix(sum / 9.0, 1.0, smoothstep(0.9, 1.0, edge));\n"
    "}\n"
    "fn around_light(way: vec3f) -> vec3f {\n"
    "    return mix(scene.ground.rgb, scene.ambient.rgb, clamp(way.y * 0.5 + 0.5, 0.0, 1.0));\n"
    "}\n"
    "// The color of a pixel before any light. What it changes by to the next\n"
    "// pixels is told, as it cannot be asked for in a branch.\n"
    "fn painted(in: Out, across: vec2f, down: vec2f) -> vec4f {\n"
    "    let layer = i32(floor((in.surface.z + 0.5) / 16.0));\n"
    "    let textured = in.surface.z - f32(layer) * 16.0;\n"
    "    if (textured < 0.5) {\n"
    "        return in.color;\n"
    "    }\n"
    "    let place = in.surface.xy;\n"
    "    if (textured > 4.5 && textured < 5.5) {\n"
    "        // Round: how far the pixel is from the edge, in pixels, below 0\n"
    "        // inside.\n"
    "        let pixel = max(sqrt(abs(across.x * down.y - across.y * down.x)), 1e-12);\n"
    "        var far: f32;\n"
    "        if (in.normal.z < 0.0) {\n"
    "            let share = place / in.normal.xy;\n"
    "            let near = length(share);\n"
    "            far = near * (near - 1.0) / max(length(share / in.normal.xy), 1e-12);\n"
    "        } else {\n"
    "            let out = abs(place) - in.normal.xy + in.normal.z;\n"
    "            far = length(max(out, vec2f(0.0))) + min(max(out.x, out.y), 0.0) - in.normal.z;\n"
    "        }\n"
    "        let ring = in.normal.w * 0.5;\n"
    "        var covered = clamp(0.5 + (ring - far) / pixel, 0.0, 1.0);\n"
    "        if (ring > 0.0) {\n"
    "            covered -= clamp(0.5 - (ring + far) / pixel, 0.0, 1.0);\n"
    "        }\n"
    "        return vec4f(in.color.rgb, in.color.a * covered);\n"
    "    }\n"
    "    if (textured > 2.5 && textured < 4.5) {\n"
    "        // Each pixel of the image a block.\n"
    "        let texel = clamp(vec2i(floor(place * 2048.0)), vec2i(0), vec2i(2047));\n"
    "        let blocky = textureLoad(atlas, texel, layer, 0);\n"
    "        if (textured > 3.5 && blocky.a < 0.5) {\n"
    "            discard;\n"
    "        }\n"
    "        return in.color * blocky;\n"
    "    }\n"
    "    let sampled = textureSampleLevel(atlas, atlas_sampler, place, layer, 0.0);\n"
    "    if (textured > 1.5 && textured < 2.5) {\n"
    "        // A letter: its atlas tells how far its edge is.\n"
    "        let edge = max(fwidth(sampled.a), 0.0001) * 0.75;\n"
    "        let coverage = smoothstep(0.5 - edge, 0.5 + edge, sampled.a);\n"
    "        if (coverage < 0.004) {\n"
    "            discard;\n"
    "        }\n"
    "        return vec4f(in.color.rgb, in.color.a * coverage);\n"
    "    }\n"
    "    return in.color * sampled;\n"
    "}\n"
    "// In 2D, that is all.\n"
    "@fragment fn flat_fragment(in: Out) -> @location(0) vec4f {\n"
    "    let across = dpdx(in.surface.xy);\n"
    "    let down = dpdy(in.surface.xy);\n"
    "    return painted(in, across, down);\n"
    "}\n"
    "@fragment fn fragment_main(in: Out, @builtin(front_facing) front: bool) -> @location(0) vec4f {\n"
    "    let across = dpdx(in.world.xyz);\n"
    "    let down = dpdy(in.world.xyz);\n"
    "    let across_image = dpdx(in.surface.xy);\n"
    "    let down_image = dpdy(in.surface.xy);\n"
    "    var base = painted(in, across_image, down_image);\n"
    "    let layer = i32(floor((in.surface.z + 0.5) / 16.0));\n"
    "    let textured = in.surface.z - f32(layer) * 16.0;\n"
    "    let bumped = textured > 9.5;\n"
    "    let glow = in.surface.w > 3.5;\n"
    "    let kind = in.surface.w - select(0.0, 4.0, glow);\n"
    "    if (kind < 0.5 || kind > 1.5) {\n"
    "        let physical = kind > 1.5;\n"
    "        let filmic = scene.ground.w > 0.0;\n"
    "        if (filmic) {\n"
    "            base = vec4f(pow(base.rgb, vec3f(2.2)), base.a);\n"
    "        }\n"
    "        var normal = normalize(in.normal.xyz);\n"
    "        if (!front) {\n"
    "            normal = -normal;\n"
    "        }\n"
    "        if (bumped) {\n"
    "            // Which way the image goes along the surface, from how both\n"
    "            // change between pixels.\n"
    "            let below = in.surface.xy + vec2f(0.0, textured - 10.0);\n"
    "            let slope = textureSampleLevel(atlas, atlas_sampler, below, layer, 0.0).xyz * 2.0 - 1.0;\n"
    "            let one = cross(down, normal);\n"
    "            let other = cross(normal, across);\n"
    "            let way = sign(dot(across, one));\n"
    "            let along = (one * across_image.x + other * down_image.x) * way;\n"
    "            let up = (one * across_image.y + other * down_image.y) * -way;\n"
    "            normal = normalize(along * slope.x / max(length(along), 1e-12) +\n"
    "                up * slope.y / max(length(up), 1e-12) + normal * max(slope.z, 0.01));\n"
    "        }\n"
    "        let to_eye = normalize(scene.eye.xyz - in.world.xyz);\n"
    "        let metalness = in.normal.w;\n"
    "        let roughness = clamp(in.world.w, 0.05, 1.0);\n"
    "        let mirror = mix(vec3f(0.04), base.rgb, metalness);\n"
    "        var lit = around_light(normal) * base.rgb;\n"
    "        if (physical) {\n"
    "            let facing = pow(1.0 - max(dot(normal, to_eye), 0.0), 5.0);\n"
    "            let sheen = mirror + (max(vec3f(1.0 - roughness), mirror) - mirror) * facing;\n"
    "            lit = lit * (1.0 - metalness) + around_light(reflect(-to_eye, normal)) * sheen;\n"
    "        }\n"
    "        let count = u32(scene.ambient.w);\n"
    "        for (var index = 0u; index < count; index++) {\n"
    "            let light = scene.lights[index];\n"
    "            var toward = light.position.xyz;\n"
    "            var strength = 1.0;\n"
    "            if (light.position.w > 0.5) {\n"
    "                let offset = light.position.xyz - in.world.xyz;\n"
    "                let distance = length(offset);\n"
    "                toward = offset / max(distance, 0.0001);\n"
    "                if (light.color.w > 0.0) {\n"
    "                    let fade = clamp(1.0 - distance / light.color.w, 0.0, 1.0);\n"
    "                    strength = fade * fade;\n"
    "                }\n"
    "                if (light.position.w > 1.5) {\n"
    "                    let cone = scene.cones[index];\n"
    "                    let full = max(light.position.w - 3.0, cone.w + 0.0001);\n"
    "                    strength *= smoothstep(cone.w, full, dot(-toward, cone.xyz));\n"
    "                }\n"
    "            }\n"
    "            if (index == 0u) {\n"
    "                strength *= main_light(in.world.xyz, normal);\n"
    "            }\n"
    "            let diffuse = max(dot(normal, toward), 0.0);\n"
    "            if (physical) {\n"
    "                if (diffuse > 0.0) {\n"
    "                    let half_way = normalize(toward + to_eye);\n"
    "                    let a = roughness * roughness;\n"
    "                    let nh = max(dot(normal, half_way), 0.0);\n"
    "                    let nv = max(dot(normal, to_eye), 0.0001);\n"
    "                    let vh = max(dot(to_eye, half_way), 0.0);\n"
    "                    let spread = nh * nh * (a * a - 1.0) + 1.0;\n"
    "                    let k = (roughness + 1.0) * (roughness + 1.0) / 8.0;\n"
    "                    let hidden = 4.0 * (diffuse * (1.0 - k) + k) * (nv * (1.0 - k) + k);\n"
    "                    let shine = mirror + (vec3f(1.0) - mirror) * pow(1.0 - vh, 5.0);\n"
    "                    let given = (vec3f(1.0) - shine) * (1.0 - metalness) * base.rgb +\n"
    "                        shine * (a * a / (spread * spread * hidden));\n"
    "                    lit += given * diffuse * light.color.rgb * strength;\n"
    "                }\n"
    "                continue;\n"
    "            }\n"
    "            var shine = 0.0;\n"
    "            if (diffuse > 0.0) {\n"
    "                let half_way = normalize(toward + to_eye);\n"
    "                shine = pow(max(dot(normal, half_way), 0.0), in.world.w) * in.normal.w;\n"
    "            }\n"
    "            lit += (base.rgb * diffuse + vec3f(shine)) * light.color.rgb * strength;\n"
    "        }\n"
    "        if (filmic) {\n"
    "            let x = lit * scene.ground.w;\n"
    "            let toned = x * (2.51 * x + 0.03) / (x * (2.43 * x + 0.59) + 0.14);\n"
    "            lit = pow(clamp(toned, vec3f(0.0), vec3f(1.0)), vec3f(1.0 / 2.2));\n"
    "        }\n"
    "        base = vec4f(lit, base.a);\n"
    "    }\n"
    "    if (scene.fog.w > 0.0) {\n"
    "        let distance = length(scene.eye.xyz - in.world.xyz);\n"
    "        let share = clamp((distance - scene.shade.x) / max(scene.fog.w - scene.shade.x, 0.0001), 0.0, 1.0);\n"
    "        if (glow) {\n"
    "            base.a *= 1.0 - share;\n"
    "        } else {\n"
    "            base = vec4f(mix(base.rgb, scene.fog.rgb, share), base.a);\n"
    "        }\n"
    "    }\n"
    "    return base;\n"
    "}\n";

// Draws what casts shadows as the scene's main light sees it: only how far
// it is, into the shadow map.
static const char graphics_shadow_shader[] =
    "struct Light { position: vec4f, color: vec4f }\n"
    "struct View {\n"
    "    eye: vec4f, ambient: vec4f, lights: array<Light, 8>,\n"
    "    ground: vec4f, fog: vec4f, shade: vec4f, shadow: mat4x4f, cones: array<vec4f, 8>,\n"
    "    camera: mat4x4f,\n"
    "}\n"
    "@group(0) @binding(0) var<uniform> scene: View;\n"
    "@group(0) @binding(5) var<storage, read> joints: array<vec4f>;\n"
    "@vertex fn shadow_vertex(@location(4) world: vec4f) -> @builtin(position) vec4f {\n"
    "    return scene.shadow * vec4f(world.xyz, 1.0);\n"
    "}\n"
    "@vertex fn copy_shadow_vertex(@location(0) corner: vec3f, @location(3) across: vec4f,\n"
    "        @location(4) up: vec4f, @location(5) toward: vec4f,\n"
    "        @location(6) stretch: vec4f) -> @builtin(position) vec4f {\n"
    "    let at = vec4f(corner * stretch.xyz, 1.0);\n"
    "    let near = vec3f(dot(across, at), dot(up, at), dot(toward, at));\n"
    "    return scene.shadow * vec4f(near + scene.eye.xyz, 1.0);\n"
    "}\n"
    "@vertex fn skin_shadow_vertex(@location(0) corner: vec3f, @location(3) across: vec4f,\n"
    "        @location(4) up: vec4f, @location(5) toward: vec4f, @location(9) light: vec4f,\n"
    "        @location(10) follows: vec4f,\n"
    "        @location(11) shares: vec4f) -> @builtin(position) vec4f {\n"
    "    var at = vec4f(0.0, 0.0, 0.0, 1.0);\n"
    "    for (var each = 0; each < 4; each++) {\n"
    "        let joint = u32(light.w + follows[each]) * 3u;\n"
    "        for (var row = 0u; row < 3u; row++) {\n"
    "            at[row] += dot(joints[joint + row], vec4f(corner, 1.0)) * shares[each];\n"
    "        }\n"
    "    }\n"
    "    let near = vec3f(dot(across, at), dot(up, at), dot(toward, at));\n"
    "    return scene.shadow * vec4f(near + scene.eye.xyz, 1.0);\n"
    "}\n";

// Shows a canvas of fixed size in the viewport (the place of the canvas in
// the window), each of its pixels a block: one triangle over the viewport.
static const char graphics_blit_shader[] =
    "// Shows what was drawn off screen in the viewport: one triangle over it.\n"
    "@group(0) @binding(0) var art: texture_2d<f32>;\n"
    "@group(0) @binding(1) var art_sampler: sampler;\n"
    "struct Out { @builtin(position) position: vec4f, @location(0) place: vec2f }\n"
    "@vertex fn blit_vertex(@builtin(vertex_index) index: u32) -> Out {\n"
    "    let corner = vec2f(f32((index << 1u) & 2u), f32(index & 2u));\n"
    "    var out: Out;\n"
    "    out.position = vec4f(corner.x * 2.0 - 1.0, 1.0 - corner.y * 2.0, 0.0, 1.0);\n"
    "    out.place = corner;\n"
    "    return out;\n"
    "}\n"
    "// A canvas of fixed size, each of its pixels a block.\n"
    "@fragment fn blit_fragment(in: Out) -> @location(0) vec4f {\n"
    "    let size = vec2f(textureDimensions(art));\n"
    "    let texel = clamp(floor(in.place * size), vec2f(0.0), size - 1.0);\n"
    "    return vec4f(textureLoad(art, vec2i(texel), 0).rgb, 1.0);\n"
    "}\n"
    "// A frame drawn with fewer pixels than the window has, smoothed.\n"
    "@fragment fn smooth_fragment(in: Out) -> @location(0) vec4f {\n"
    "    return textureSampleLevel(art, art_sampler, in.place, 0.0);\n"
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

// How the vertex shaders read copies of shapes: the corners (then the joints
// they follow), then a row per copy.
static const WGPUVertexAttribute graphics_corner_attributes[5] = {
    {.format = WGPUVertexFormat_Float32x3, .offset = 0, .shaderLocation = 0},
    {.format = WGPUVertexFormat_Float32x3, .offset = 12, .shaderLocation = 1},
    {.format = WGPUVertexFormat_Float32x2, .offset = 24, .shaderLocation = 2},
    {.format = WGPUVertexFormat_Float32x4, .offset = 32, .shaderLocation = 10},
    {.format = WGPUVertexFormat_Float32x4, .offset = 48, .shaderLocation = 11},
};
static const WGPUVertexAttribute graphics_copy_attributes[7] = {
    {.format = WGPUVertexFormat_Float32x4, .offset = 0, .shaderLocation = 3},
    {.format = WGPUVertexFormat_Float32x4, .offset = 16, .shaderLocation = 4},
    {.format = WGPUVertexFormat_Float32x4, .offset = 32, .shaderLocation = 5},
    {.format = WGPUVertexFormat_Float32x4, .offset = 48, .shaderLocation = 6},
    {.format = WGPUVertexFormat_Float32x4, .offset = 64, .shaderLocation = 7},
    {.format = WGPUVertexFormat_Float32x4, .offset = 80, .shaderLocation = 8},
    {.format = WGPUVertexFormat_Float32x4, .offset = 96, .shaderLocation = 9},
};
// Those of vertices, and of quads.
static const WGPUVertexAttribute graphics_plain_attributes[5] = {
    {.format = WGPUVertexFormat_Float32x4, .offset = 0, .shaderLocation = 0},
    {.format = WGPUVertexFormat_Float32x4, .offset = 16, .shaderLocation = 1},
    {.format = WGPUVertexFormat_Float32x4, .offset = 32, .shaderLocation = 2},
    {.format = WGPUVertexFormat_Float32x4, .offset = 48, .shaderLocation = 3},
    {.format = WGPUVertexFormat_Float32x4, .offset = 64, .shaderLocation = 4},
};

// The buffers each vertex shader reads (GRAPHICS_DRAW_...). (Those of the
// shadow map read some of the attributes.)
static const WGPUVertexBufferLayout graphics_draw_buffers[GRAPHICS_DRAWS][2] = {
    [GRAPHICS_DRAW_VERTICES] = {{.stepMode = WGPUVertexStepMode_Vertex,
                                 .arrayStride = GRAPHICS_VERTEX_FLOATS * sizeof(float),
                                 .attributeCount = 5,
                                 .attributes = graphics_plain_attributes}},
    [GRAPHICS_DRAW_QUADS] = {{.stepMode = WGPUVertexStepMode_Instance,
                              .arrayStride = GRAPHICS_QUAD_FLOATS * sizeof(float),
                              .attributeCount = 4,
                              .attributes = graphics_plain_attributes}},
    [GRAPHICS_DRAW_COPIES] = {{.stepMode = WGPUVertexStepMode_Vertex,
                               .arrayStride = GRAPHICS_CORNER_FLOATS * sizeof(float),
                               .attributeCount = 3,
                               .attributes = graphics_corner_attributes},
                              {.stepMode = WGPUVertexStepMode_Instance,
                               .arrayStride = GRAPHICS_COPY_FLOATS * sizeof(float),
                               .attributeCount = 7,
                               .attributes = graphics_copy_attributes}},
    [GRAPHICS_DRAW_SKINS] = {{.stepMode = WGPUVertexStepMode_Vertex,
                              .arrayStride = GRAPHICS_SKIN_FLOATS * sizeof(float),
                              .attributeCount = 5,
                              .attributes = graphics_corner_attributes},
                             {.stepMode = WGPUVertexStepMode_Instance,
                              .arrayStride = GRAPHICS_COPY_FLOATS * sizeof(float),
                              .attributeCount = 7,
                              .attributes = graphics_copy_attributes}},
};
static const size_t graphics_draw_buffer_counts[GRAPHICS_DRAWS] = {1, 1, 2, 2};

// The pipeline drawing segments of `kind` whose vertices the shader `draw`
// gives (GRAPHICS_DRAW_...).
static WGPURenderPipeline graphics_pipeline(int32_t kind, int draw, uint32_t samples) {
    static const char *const vertex_shaders[GRAPHICS_DRAWS] = {"vertex_main", "quad_vertex",
                                                               "copy_vertex", "skin_vertex"};
    bool depth = kind != GRAPHICS_FLAT;
    bool writes = kind == GRAPHICS_SOLID || kind == GRAPHICS_SOLID_TWO_SIDED;
    bool glows = kind == GRAPHICS_GLOWING || kind == GRAPHICS_GLOWING_TWO_SIDED;
    bool culls = kind == GRAPHICS_SOLID || kind == GRAPHICS_CLEAR_SOLID || kind == GRAPHICS_GLOWING;
    WGPUBlendState blend = {
        .color = {.operation = WGPUBlendOperation_Add,
                  .srcFactor = WGPUBlendFactor_SrcAlpha,
                  .dstFactor = glows ? WGPUBlendFactor_One : WGPUBlendFactor_OneMinusSrcAlpha},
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
        .module = gpu.shader,
        .entryPoint = graphics_text(depth ? "fragment_main" : "flat_fragment"),
        .targetCount = 1,
        .targets = &target,
    };
    WGPUDepthStencilState stencil = {
        .format = WGPUTextureFormat_Depth24Plus,
        .depthWriteEnabled = writes ? WGPUOptionalBool_True : WGPUOptionalBool_False,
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
        .layout = gpu.layout,
        .vertex = {.module = gpu.shader,
                   .entryPoint = graphics_text(vertex_shaders[draw]),
                   .bufferCount = graphics_draw_buffer_counts[draw],
                   .buffers = graphics_draw_buffers[draw]},
        .primitive = {.topology = WGPUPrimitiveTopology_TriangleList,
                      .stripIndexFormat = WGPUIndexFormat_Undefined,
                      .frontFace = WGPUFrontFace_CCW,
                      .cullMode = culls ? WGPUCullMode_Back : WGPUCullMode_None},
        .depthStencil = &stencil,
        .multisample = {.count = samples, .mask = 0xFFFFFFFF},
        .fragment = &fragment,
    };
    return wgpu.DeviceCreateRenderPipeline(gpu.device, &descriptor);
}

// The bind group showing `view`, scaled, instead of the one before.
static void graphics_blit_from(WGPUTextureView view) {
    if (gpu.blit_group != NULL) {
        wgpu.BindGroupRelease(gpu.blit_group);
    }
    WGPUBindGroupEntry bound[2] = {{.binding = 0, .textureView = view},
                                   {.binding = 1, .sampler = gpu.sampler}};
    WGPUBindGroupDescriptor group = {
        .layout = gpu.blit_bindings, .entryCount = 2, .entries = bound};
    gpu.blit_group = wgpu.DeviceCreateBindGroup(gpu.device, &group);
}

// The canvas of fixed size's textures, at its size now (again when a
// canvas that grows changes size), and the bind group showing it.
static void graphics_art_textures(void) {
    if (gpu.art != NULL) {
        wgpu.TextureViewRelease(gpu.art_view);
        wgpu.TextureRelease(gpu.art);
        wgpu.TextureRelease(gpu.art_depth);
    }
    gpu.art_width = (uint32_t)graphics_canvas.width;
    gpu.art_height = (uint32_t)graphics_canvas.height;
    WGPUTextureDescriptor art = {
        .usage = WGPUTextureUsage_RenderAttachment | WGPUTextureUsage_TextureBinding,
        .dimension = WGPUTextureDimension_2D,
        .size = {(uint32_t)graphics_canvas.width, (uint32_t)graphics_canvas.height, 1},
        .format = gpu.format,
        .mipLevelCount = 1,
        .sampleCount = 1,
    };
    gpu.art = wgpu.DeviceCreateTexture(gpu.device, &art);
    gpu.art_view = wgpu.TextureCreateView(gpu.art, NULL);
    WGPUTextureDescriptor depth = art;
    depth.usage = WGPUTextureUsage_RenderAttachment;
    depth.format = WGPUTextureFormat_Depth24Plus;
    gpu.art_depth = wgpu.DeviceCreateTexture(gpu.device, &depth);
    graphics_blit_from(gpu.art_view);
}

// The pipelines showing what was drawn off screen: a canvas of fixed size,
// or a frame with fewer pixels than the window.
static void graphics_start_blit(void) {
    WGPUBindGroupLayoutEntry entries[2] = {
        {.binding = 0,
         .visibility = WGPUShaderStage_Fragment,
         .texture = {.sampleType = WGPUTextureSampleType_Float,
                     .viewDimension = WGPUTextureViewDimension_2D}},
        {.binding = 1,
         .visibility = WGPUShaderStage_Fragment,
         .sampler = {.type = WGPUSamplerBindingType_Filtering}},
    };
    WGPUBindGroupLayoutDescriptor bindings = {.entryCount = 2, .entries = entries};
    gpu.blit_bindings = wgpu.DeviceCreateBindGroupLayout(gpu.device, &bindings);
    WGPUPipelineLayoutDescriptor layout_descriptor = {.bindGroupLayoutCount = 1,
                                                      .bindGroupLayouts = &gpu.blit_bindings};
    WGPUPipelineLayout blit_layout = wgpu.DeviceCreatePipelineLayout(gpu.device, &layout_descriptor);
    WGPUShaderSourceWGSL source = {
        .chain = {.sType = WGPUSType_ShaderSourceWGSL},
        .code = graphics_text(graphics_blit_shader),
    };
    WGPUShaderModuleDescriptor module = {.nextInChain = &source.chain,
                                         .label = graphics_text("destrier canvas")};
    WGPUShaderModule blit = wgpu.DeviceCreateShaderModule(gpu.device, &module);
    WGPUColorTargetState target = {.format = gpu.format, .writeMask = WGPUColorWriteMask_All};
    WGPUFragmentState fragment = {
        .module = blit,
        .entryPoint = graphics_text("blit_fragment"),
        .targetCount = 1,
        .targets = &target,
    };
    WGPURenderPipelineDescriptor descriptor = {
        .label = graphics_text("destrier canvas"),
        .layout = blit_layout,
        .vertex = {.module = blit, .entryPoint = graphics_text("blit_vertex")},
        .primitive = {.topology = WGPUPrimitiveTopology_TriangleList,
                      .stripIndexFormat = WGPUIndexFormat_Undefined,
                      .frontFace = WGPUFrontFace_CCW,
                      .cullMode = WGPUCullMode_None},
        .multisample = {.count = 1, .mask = 0xFFFFFFFF},
        .fragment = &fragment,
    };
    gpu.blit = wgpu.DeviceCreateRenderPipeline(gpu.device, &descriptor);
    fragment.entryPoint = graphics_text("smooth_fragment");
    gpu.smooth_blit = wgpu.DeviceCreateRenderPipeline(gpu.device, &descriptor);
    wgpu.ShaderModuleRelease(blit);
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

// The shadow map, `side` texels each way.
static void graphics_size_shadow_map(uint32_t side) {
    if (gpu.shadow_map != NULL) {
        wgpu.TextureViewRelease(gpu.shadow_view);
        wgpu.TextureRelease(gpu.shadow_map);
    }
    WGPUTextureDescriptor map = {
        .usage = WGPUTextureUsage_RenderAttachment | WGPUTextureUsage_TextureBinding,
        .dimension = WGPUTextureDimension_2D,
        .size = {side, side, 1},
        .format = WGPUTextureFormat_Depth32Float,
        .mipLevelCount = 1,
        .sampleCount = 1,
    };
    gpu.shadow_map = wgpu.DeviceCreateTexture(gpu.device, &map);
    gpu.shadow_view = wgpu.TextureCreateView(gpu.shadow_map, NULL);
    gpu.shadow_held = 0;
}

// What draws the shadow map, the first time a scene has shadows. Both sides
// of a solid cast: a plane has only one.
static void graphics_start_shadows(void) {
    graphics_size_shadow_map(GRAPHICS_SHADOW_MAP);
    WGPUBindGroupLayoutEntry entries[2] = {
        {.binding = 0,
         .visibility = WGPUShaderStage_Vertex,
         .buffer = {.type = WGPUBufferBindingType_Uniform,
                    .hasDynamicOffset = true,
                    .minBindingSize = GRAPHICS_VIEW_BYTES}},
        {.binding = 5,
         .visibility = WGPUShaderStage_Vertex,
         .buffer = {.type = WGPUBufferBindingType_ReadOnlyStorage}},
    };
    WGPUBindGroupLayoutDescriptor bindings = {.entryCount = 2, .entries = entries};
    gpu.shadow_bindings = wgpu.DeviceCreateBindGroupLayout(gpu.device, &bindings);
    WGPUPipelineLayoutDescriptor layout_descriptor = {.bindGroupLayoutCount = 1,
                                                      .bindGroupLayouts = &gpu.shadow_bindings};
    WGPUShaderSourceWGSL source = {
        .chain = {.sType = WGPUSType_ShaderSourceWGSL},
        .code = graphics_text(graphics_shadow_shader),
    };
    WGPUShaderModuleDescriptor module = {.nextInChain = &source.chain,
                                         .label = graphics_text("destrier shadows")};
    WGPUShaderModule shader = wgpu.DeviceCreateShaderModule(gpu.device, &module);
    WGPUStencilFaceState keep = {.compare = WGPUCompareFunction_Always,
                                 .failOp = WGPUStencilOperation_Keep,
                                 .depthFailOp = WGPUStencilOperation_Keep,
                                 .passOp = WGPUStencilOperation_Keep};
    WGPUDepthStencilState depth = {
        .format = WGPUTextureFormat_Depth32Float,
        .depthWriteEnabled = WGPUOptionalBool_True,
        .depthCompare = WGPUCompareFunction_Less,
        .stencilFront = keep,
        .stencilBack = keep,
    };
    WGPURenderPipelineDescriptor descriptor = {
        .label = graphics_text("destrier shadows"),
        .layout = wgpu.DeviceCreatePipelineLayout(gpu.device, &layout_descriptor),
        .vertex = {.module = shader},
        .primitive = {.topology = WGPUPrimitiveTopology_TriangleList,
                      .stripIndexFormat = WGPUIndexFormat_Undefined,
                      .frontFace = WGPUFrontFace_CCW,
                      .cullMode = WGPUCullMode_None},
        .depthStencil = &depth,
        .multisample = {.count = 1, .mask = 0xFFFFFFFF},
    };
    static const char *const vertex_shaders[GRAPHICS_DRAWS] = {
        "shadow_vertex", NULL, "copy_shadow_vertex", "skin_shadow_vertex"};
    for (int draw = 0; draw < GRAPHICS_DRAWS; draw++) {
        if (vertex_shaders[draw] != NULL) {
            descriptor.vertex.entryPoint = graphics_text(vertex_shaders[draw]);
            descriptor.vertex.bufferCount = graphics_draw_buffer_counts[draw];
            descriptor.vertex.buffers = graphics_draw_buffers[draw];
            gpu.shadow_pipelines[draw] = wgpu.DeviceCreateRenderPipeline(gpu.device, &descriptor);
        }
    }
    wgpu.ShaderModuleRelease(shader);
}

// Draws what `segment` holds, its pipeline set.
static void graphics_draw_segment(WGPURenderPassEncoder pass, const GraphicsSegment *segment) {
    int draw = graphics_draw_of(segment);
    if (draw == GRAPHICS_DRAW_VERTICES) {
        wgpu.RenderPassEncoderSetVertexBuffer(pass, 0, gpu.vertices.buffer, 0, gpu.vertices.size);
        wgpu.RenderPassEncoderDraw(pass, segment->count, 1, segment->first, 0);
        return;
    }
    if (draw == GRAPHICS_DRAW_QUADS) {
        uint64_t stride = sizeof(GraphicsQuad);
        wgpu.RenderPassEncoderSetVertexBuffer(pass, 0, gpu.quads.buffer,
                                              segment->copy_first * stride,
                                              segment->copies * stride);
        wgpu.RenderPassEncoderDraw(pass, segment->count, segment->copies, 0, 0);
        return;
    }
    const GraphicsStore *store = segment->source == GRAPHICS_FROM_LOOSE   ? &gpu.loose
                                 : segment->source == GRAPHICS_FROM_SKINS ? &gpu.skins
                                                                          : &gpu.shapes;
    uint64_t stride = GRAPHICS_COPY_FLOATS * sizeof(float);
    wgpu.RenderPassEncoderSetVertexBuffer(pass, 0, store->corners.buffer, 0, store->corners.size);
    wgpu.RenderPassEncoderSetVertexBuffer(pass, 1, gpu.copies.buffer, segment->copy_first * stride,
                                          segment->copies * stride);
    wgpu.RenderPassEncoderSetIndexBuffer(pass, store->indices.buffer, WGPUIndexFormat_Uint32, 0,
                                         store->indices.size);
    wgpu.RenderPassEncoderDrawIndexed(pass, segment->count, segment->copies, segment->first, 0, 0);
}

// Draws the shadow map of the scene that the frame's segment `at` starts.
static void graphics_draw_shadows(WGPUCommandEncoder encoder, const GraphicsFrame *frame,
                                  size_t at) {
    const GraphicsSegment *segment = &frame->segments[at];
    WGPURenderPassDepthStencilAttachment depth = {
        .view = gpu.shadow_view,
        .depthLoadOp = WGPULoadOp_Clear,
        .depthStoreOp = WGPUStoreOp_Store,
        .depthClearValue = 1.0f,
        .stencilLoadOp = WGPULoadOp_Undefined,
        .stencilStoreOp = WGPUStoreOp_Undefined,
    };
    WGPURenderPassDescriptor descriptor = {.depthStencilAttachment = &depth};
    WGPURenderPassEncoder pass = wgpu.CommandEncoderBeginRenderPass(encoder, &descriptor);
    uint32_t offset = (uint32_t)(segment->view * GRAPHICS_VIEW_FLOATS * sizeof(float));
    wgpu.RenderPassEncoderSetBindGroup(pass, 0, gpu.shadow_group, 1, &offset);
    if (segment->shadow_count > 0) {
        wgpu.RenderPassEncoderSetPipeline(pass, gpu.shadow_pipelines[GRAPHICS_DRAW_VERTICES]);
        wgpu.RenderPassEncoderSetVertexBuffer(pass, 0, gpu.vertices.buffer, 0, gpu.vertices.size);
        wgpu.RenderPassEncoderDraw(pass, segment->shadow_count, 1, segment->shadow_first, 0);
    }
    do {
        if (segment->casts) {
            wgpu.RenderPassEncoderSetPipeline(pass,
                                              gpu.shadow_pipelines[graphics_draw_of(segment)]);
            graphics_draw_segment(pass, segment);
        }
        segment++;
    } while (++at < frame->segment_count && !segment->clear_depth);
    wgpu.RenderPassEncoderEnd(pass);
    wgpu.RenderPassEncoderRelease(pass);
}

// The atlas's texture, of `layers` layers.
static void graphics_size_atlas(int32_t layers) {
    if (gpu.atlas != NULL) {
        wgpu.TextureViewRelease(gpu.atlas_view);
        wgpu.TextureRelease(gpu.atlas);
    }
    WGPUTextureDescriptor atlas = {
        .usage = WGPUTextureUsage_TextureBinding | WGPUTextureUsage_CopyDst,
        .dimension = WGPUTextureDimension_2D,
        .size = {GRAPHICS_ATLAS, GRAPHICS_ATLAS, (uint32_t)layers},
        .format = WGPUTextureFormat_RGBA8Unorm,
        .mipLevelCount = 1,
        .sampleCount = 1,
    };
    gpu.atlas = wgpu.DeviceCreateTexture(gpu.device, &atlas);
    WGPUTextureViewDescriptor view = {
        .format = WGPUTextureFormat_RGBA8Unorm,
        .dimension = WGPUTextureViewDimension_2DArray,
        .mipLevelCount = 1,
        .arrayLayerCount = (uint32_t)layers,
        .aspect = WGPUTextureAspect_All,
        .usage = WGPUTextureUsage_TextureBinding,
    };
    gpu.atlas_view = wgpu.TextureCreateView(gpu.atlas, &view);
    gpu.atlas_layers = layers;
}

// The bindings (the uniforms of a scene, at an offset per scene; the
// atlas; its sampler; the shadow map; its sampler; where the joints of the
// frame's models are), the atlas, and the shaders.
static void graphics_start_pipelines(void) {
    WGPUBindGroupLayoutEntry entries[6] = {
        {.binding = 0,
         .visibility = WGPUShaderStage_Fragment | WGPUShaderStage_Vertex,
         .buffer = {.type = WGPUBufferBindingType_Uniform,
                    .hasDynamicOffset = true,
                    .minBindingSize = GRAPHICS_VIEW_BYTES}},
        {.binding = 1,
         .visibility = WGPUShaderStage_Fragment,
         .texture = {.sampleType = WGPUTextureSampleType_Float,
                     .viewDimension = WGPUTextureViewDimension_2DArray}},
        {.binding = 2,
         .visibility = WGPUShaderStage_Fragment,
         .sampler = {.type = WGPUSamplerBindingType_Filtering}},
        {.binding = 3,
         .visibility = WGPUShaderStage_Fragment,
         .texture = {.sampleType = WGPUTextureSampleType_Depth,
                     .viewDimension = WGPUTextureViewDimension_2D}},
        {.binding = 4,
         .visibility = WGPUShaderStage_Fragment,
         .sampler = {.type = WGPUSamplerBindingType_Comparison}},
        {.binding = 5,
         .visibility = WGPUShaderStage_Vertex,
         .buffer = {.type = WGPUBufferBindingType_ReadOnlyStorage}},
    };
    WGPUBindGroupLayoutDescriptor bindings = {.entryCount = 6, .entries = entries};
    gpu.bindings = wgpu.DeviceCreateBindGroupLayout(gpu.device, &bindings);
    WGPUPipelineLayoutDescriptor layout_descriptor = {.bindGroupLayoutCount = 1,
                                                      .bindGroupLayouts = &gpu.bindings};
    gpu.layout = wgpu.DeviceCreatePipelineLayout(gpu.device, &layout_descriptor);
    graphics_size_atlas(1);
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
    sampler.compare = WGPUCompareFunction_LessEqual;
    gpu.shadow_sampler = wgpu.DeviceCreateSampler(gpu.device, &sampler);
    graphics_size_shadow_map(1);
    WGPUShaderSourceWGSL source = {
        .chain = {.sType = WGPUSType_ShaderSourceWGSL},
        .code = graphics_text(graphics_shader),
    };
    WGPUShaderModuleDescriptor descriptor = {.nextInChain = &source.chain,
                                             .label = graphics_text("destrier")};
    gpu.shader = wgpu.DeviceCreateShaderModule(gpu.device, &descriptor);
    if (graphics_canvas.on) {
        graphics_start_blit();
        graphics_art_textures();
    }
}

// A buffer for `needed` bytes of `usage`, grown (doubling) when too small;
// gives whether it is new.
static bool graphics_buffer(GraphicsBuffer *buffer, uint64_t needed, WGPUBufferUsage usage) {
    if (needed <= buffer->size) {
        return false;
    }
    if (buffer->buffer != NULL) {
        wgpu.BufferRelease(buffer->buffer);
    }
    uint64_t room = buffer->size == 0 ? 65536 : buffer->size;
    while (room < needed) {
        room *= 2;
    }
    WGPUBufferDescriptor descriptor = {.usage = usage | WGPUBufferUsage_CopyDst, .size = room};
    buffer->buffer = wgpu.DeviceCreateBuffer(gpu.device, &descriptor);
    buffer->size = room;
    return true;
}

// Fills a buffer with the `bytes` bytes at `from`; gives whether it is new.
static bool graphics_upload(GraphicsBuffer *buffer, const void *from, uint64_t bytes,
                            WGPUBufferUsage usage) {
    if (bytes == 0) {
        return false;
    }
    bool made = graphics_buffer(buffer, bytes, usage);
    wgpu.QueueWriteBuffer(gpu.queue, buffer->buffer, 0, from, bytes);
    return made;
}

// Copies the corners (of `floats` each) and the indices added since the last
// time to their buffers: all of them when one is new, or they moved.
static void graphics_upload_store(GraphicsStore *store, const float *corners, size_t corner_count,
                                  size_t floats, const uint32_t *indices, size_t index_count,
                                  int32_t generation) {
    uint64_t stride = floats * sizeof(float);
    if (graphics_buffer(&store->corners, corner_count * stride, WGPUBufferUsage_Vertex) ||
        store->generation != generation) {
        store->corner_count = 0;
    }
    if (graphics_buffer(&store->indices, index_count * sizeof *indices, WGPUBufferUsage_Index) ||
        store->generation != generation) {
        store->index_count = 0;
    }
    store->generation = generation;
    if (store->corner_count < corner_count) {
        wgpu.QueueWriteBuffer(gpu.queue, store->corners.buffer, store->corner_count * stride,
                              corners + store->corner_count * floats,
                              (corner_count - store->corner_count) * stride);
        store->corner_count = corner_count;
    }
    if (store->index_count < index_count) {
        wgpu.QueueWriteBuffer(gpu.queue, store->indices.buffer,
                              store->index_count * sizeof *indices, indices + store->index_count,
                              (index_count - store->index_count) * sizeof *indices);
        store->index_count = index_count;
    }
}

// Copies the rows of the atlas that changed to its texture; gives whether
// the texture is new.
static bool graphics_upload_atlas(void) {
    bool grown = graphics_atlas.layer_count > gpu.atlas_layers;
    if (grown) {
        graphics_size_atlas(graphics_atlas.layer_count);
    }
    for (int32_t layer = 0; layer < graphics_atlas.layer_count; layer++) {
        int32_t from = graphics_atlas.layers[layer].dirty_top;
        int32_t to = graphics_atlas.layers[layer].dirty_bottom;
        if (grown) {
            from = 0;
            to = graphics_atlas_rows(layer);
        }
        graphics_atlas.layers[layer].dirty_top = GRAPHICS_ATLAS;
        graphics_atlas.layers[layer].dirty_bottom = 0;
        if (to <= from) {
            continue;
        }
        uint32_t rows = (uint32_t)(to - from);
        WGPUTexelCopyTextureInfo destination = {
            .texture = gpu.atlas,
            .origin = {0, (uint32_t)from, (uint32_t)layer},
            .aspect = WGPUTextureAspect_All,
        };
        WGPUTexelCopyBufferLayout layout = {
            .bytesPerRow = GRAPHICS_ATLAS * 4,
            .rowsPerImage = rows,
        };
        WGPUExtent3D size = {GRAPHICS_ATLAS, rows, 1};
        wgpu.QueueWriteTexture(
            gpu.queue, &destination,
            graphics_atlas.layers[layer].pixels + (size_t)from * GRAPHICS_ATLAS * 4,
            (size_t)rows * GRAPHICS_ATLAS * 4, &layout, &size);
    }
    return grown;
}

// Android takes a window's surface back from a thread of its own, at any
// time, and may give another before the loop hears of it: SDL says nothing
// of a pause whose resume came before the loop asked for events. A surface
// is used with this lock held, which the activity takes before it lets
// Android have the surface back (`nativeSurface`).
static pthread_mutex_t graphics_surface_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t graphics_surface_came = PTHREAD_COND_INITIALIZER;
// Whether the main window has a surface to draw on now, and whether
// `gpu.surface` was made from one taken back since.
static bool graphics_surface_there = true;
static bool graphics_surface_lost = false;

// Lets go of the main window's surface if Android took it back (the lock
// held).
static void graphics_drop_lost_surface(void) {
    if (graphics_surface_lost && gpu.surface != NULL) {
        wgpu.SurfaceRelease(gpu.surface);
        gpu.surface = NULL;
    }
    graphics_surface_lost = false;
}

// Whether `gpu.surface` can still be drawn on. wgpu-native ends the program
// when it is told to configure one that cannot.
static bool graphics_surface_works(void) {
    WGPUSurfaceCapabilities capabilities = {0};
    if (wgpu.SurfaceGetCapabilities(gpu.surface, gpu.adapter, &capabilities) !=
        WGPUStatus_Success) {
        return false;
    }
    bool works = capabilities.formatCount > 0;
    wgpu.SurfaceCapabilitiesFreeMembers(capabilities);
    return works;
}

// The multisampled color and depth textures for the current size.
static void graphics_size_textures(void) {
    if (gpu.color != NULL) {
        wgpu.TextureRelease(gpu.color);
        wgpu.TextureRelease(gpu.depth);
    }
    if (gpu.small != NULL) {
        wgpu.TextureRelease(gpu.small);
        gpu.small = NULL;
    }
    bool limited = gpu.share > 0.0 && gpu.share < 1.0;
    gpu.small_width = limited ? (uint32_t)ceil(gpu.width * gpu.share) : gpu.width;
    gpu.small_height = limited ? (uint32_t)ceil(gpu.height * gpu.share) : gpu.height;
    WGPUTextureDescriptor color = {
        .usage = WGPUTextureUsage_RenderAttachment,
        .dimension = WGPUTextureDimension_2D,
        .size = {gpu.small_width, gpu.small_height, 1},
        .format = gpu.format,
        .mipLevelCount = 1,
        .sampleCount = GRAPHICS_SAMPLES,
    };
    gpu.color = wgpu.DeviceCreateTexture(gpu.device, &color);
    WGPUTextureDescriptor depth = color;
    depth.format = WGPUTextureFormat_Depth24Plus;
    gpu.depth = wgpu.DeviceCreateTexture(gpu.device, &depth);
    if (limited) {
        WGPUTextureDescriptor small = color;
        small.usage = WGPUTextureUsage_RenderAttachment | WGPUTextureUsage_TextureBinding;
        small.sampleCount = 1;
        gpu.small = wgpu.DeviceCreateTexture(gpu.device, &small);
        if (gpu.blit_bindings == NULL) {
            graphics_start_blit();
        }
        WGPUTextureView view = wgpu.TextureCreateView(gpu.small, NULL);
        graphics_blit_from(view);
        wgpu.TextureViewRelease(view);
    }
    pthread_mutex_lock(&graphics_surface_lock);
    graphics_drop_lost_surface();
    if (graphics_phone && gpu.surface != NULL && !graphics_surface_works()) {
        wgpu.SurfaceRelease(gpu.surface);
        gpu.surface = NULL;
    }
    if (gpu.surface == NULL && graphics_phone) {
        // A phone's app without a surface draws nothing until it has one
        // (graphics_renew_surface).
    } else if (gpu.surface == NULL) {
        if (gpu.target != NULL) {
            wgpu.TextureRelease(gpu.target);
        }
        WGPUTextureDescriptor target = color;
        target.usage = WGPUTextureUsage_RenderAttachment | WGPUTextureUsage_CopySrc;
        target.size = (WGPUExtent3D){gpu.width, gpu.height, 1};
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
    pthread_mutex_unlock(&graphics_surface_lock);
}

// The main window's width in logical pixels (0: as many as it has pixels).
static double graphics_window_width = 0;

// The main window's textures, for its size now, with no more than `ratio`
// pixels for each logical one (0: all there are).
static void graphics_size_window(double ratio) {
    double density = graphics_window_width > 0 ? gpu.width / graphics_window_width : 1.0;
    gpu.share = ratio > 0.0 && ratio < density ? ratio / density : 1.0;
    graphics_size_textures();
    graphics_canvas.pixel_width = gpu.small_width;
    graphics_canvas.pixel_height = gpu.small_height;
}

// Draws the encoded frame into `view` (the window's next image, or the
// off-screen target).
static void graphics_draw(WGPUTextureView view) {
    GraphicsFrame *frame = &graphics_frame;
    // (Never without one: a scene's vertices may all be of kept shapes.)
    graphics_buffer(&gpu.vertices, 1, WGPUBufferUsage_Vertex);
    graphics_upload(&gpu.vertices, frame->vertices,
                    frame->vertex_count * GRAPHICS_VERTEX_FLOATS * sizeof(float),
                    WGPUBufferUsage_Vertex);
    graphics_upload(&gpu.quads, frame->quads, frame->quad_count * sizeof *frame->quads,
                    WGPUBufferUsage_Vertex);
    if (frame->copy_count > 0) {
        graphics_upload(&gpu.copies, frame->copies,
                        frame->copy_count * GRAPHICS_COPY_FLOATS * sizeof(float),
                        WGPUBufferUsage_Vertex);
        graphics_upload_store(&gpu.shapes, graphics_shapes.corners, graphics_shapes.count,
                              GRAPHICS_CORNER_FLOATS, graphics_shapes.indices,
                              graphics_shapes.index_count, graphics_shapes.generation);
        graphics_upload_store(&gpu.loose, frame->loose, frame->loose_count, GRAPHICS_CORNER_FLOATS,
                              frame->loose_indices, frame->loose_index_count,
                              gpu.loose.generation + 1);
        graphics_upload_store(&gpu.skins, graphics_skins.corners, graphics_skins.count,
                              GRAPHICS_SKIN_FLOATS, graphics_skins.indices,
                              graphics_skins.index_count, 0);
    }
    bool shadows = false;
    for (size_t index = 0; index < frame->segment_count; index++) {
        shadows = shadows || frame->segments[index].shadows;
    }
    bool renewed = gpu.group == NULL;
    if (shadows && gpu.shadow_bindings == NULL) {
        graphics_start_shadows();
        renewed = true;
    }
    renewed |= graphics_upload_atlas();
    renewed |= graphics_buffer(&gpu.joints, 1, WGPUBufferUsage_Storage);
    renewed |= graphics_upload(&gpu.joints, frame->joints,
                               frame->joint_count * GRAPHICS_JOINT_FLOATS * sizeof(float),
                               WGPUBufferUsage_Storage);
    renewed |= graphics_upload(&gpu.uniforms, frame->views,
                               frame->view_count * GRAPHICS_VIEW_FLOATS * sizeof(float),
                               WGPUBufferUsage_Uniform);
    if (renewed) {
        if (gpu.group != NULL) {
            wgpu.BindGroupRelease(gpu.group);
        }
        if (gpu.shadow_group != NULL) {
            wgpu.BindGroupRelease(gpu.shadow_group);
        }
        WGPUBindGroupEntry entries[6] = {
            {.binding = 0,
             .buffer = gpu.uniforms.buffer,
             .offset = 0,
             .size = GRAPHICS_VIEW_BYTES},
            {.binding = 1, .textureView = gpu.atlas_view},
            {.binding = 2, .sampler = gpu.sampler},
            {.binding = 3, .textureView = gpu.shadow_view},
            {.binding = 4, .sampler = gpu.shadow_sampler},
            {.binding = 5, .buffer = gpu.joints.buffer, .offset = 0, .size = gpu.joints.size},
        };
        WGPUBindGroupDescriptor descriptor = {
            .layout = gpu.bindings, .entryCount = 6, .entries = entries};
        gpu.group = wgpu.DeviceCreateBindGroup(gpu.device, &descriptor);
        if (gpu.shadow_bindings != NULL) {
            // (The map cannot be read while it is drawn.)
            const WGPUBindGroupEntry read[2] = {entries[0], entries[5]};
            descriptor.layout = gpu.shadow_bindings;
            descriptor.entryCount = 2;
            descriptor.entries = read;
            gpu.shadow_group = wgpu.DeviceCreateBindGroup(gpu.device, &descriptor);
        }
    }
    // With a canvas of fixed size, drawn on it (one sample: no smoothing),
    // then shown scaled in the window.
    bool art = graphics_canvas.on && gpu.art != NULL;
    if (art && (gpu.art_width != (uint32_t)graphics_canvas.width ||
                gpu.art_height != (uint32_t)graphics_canvas.height)) {
        graphics_art_textures();
    }
    WGPUTextureView color = wgpu.TextureCreateView(art ? gpu.art : gpu.color, NULL);
    WGPUTextureView depth = wgpu.TextureCreateView(art ? gpu.art_depth : gpu.depth, NULL);
    WGPUCommandEncoder encoder = wgpu.DeviceCreateCommandEncoder(gpu.device, NULL);
    // With fewer pixels than the window, drawn off screen too.
    bool limited = !art && gpu.small != NULL;
    WGPUTextureView shown = limited ? wgpu.TextureCreateView(gpu.small, NULL) : view;
    // One pass, until a 3D scene starts: its shadow map comes first, and its
    // depth starts empty. Only the last one's pixels are smoothed, and what
    // no pass reads again is not kept.
    size_t last = 0;
    for (size_t index = 0; index < frame->segment_count; index++) {
        last = frame->segments[index].clear_depth ? index : last;
    }
    WGPURenderPassEncoder pass = NULL;
    uint32_t across = art ? gpu.art_width : gpu.small_width;
    uint32_t down = art ? gpu.art_height : gpu.small_height;
    for (size_t index = 0; index < frame->segment_count; index++) {
        const GraphicsSegment *segment = &frame->segments[index];
        bool first = pass == NULL;
        if (first && index < last && segment->count == 0 && !segment->clear_depth) {
            continue;
        }
        if (first || segment->clear_depth) {
            if (pass != NULL) {
                wgpu.RenderPassEncoderEnd(pass);
                wgpu.RenderPassEncoderRelease(pass);
            }
            // (The map there is stays while nothing that casts moves.)
            if (segment->shadows && (frame->shadowed != 1 || frame->shadow_map == 0 ||
                                     frame->shadow_map != gpu.shadow_held)) {
                graphics_draw_shadows(encoder, frame, index);
                gpu.shadow_held = frame->shadowed == 1 ? frame->shadow_map : 0;
            }
            WGPURenderPassColorAttachment attachment = {
                .view = color,
                .depthSlice = WGPU_DEPTH_SLICE_UNDEFINED,
                .resolveTarget = art || index < last ? NULL : shown,
                .loadOp = first ? WGPULoadOp_Clear : WGPULoadOp_Load,
                .storeOp = art || index < last ? WGPUStoreOp_Store : WGPUStoreOp_Discard,
                .clearValue = {frame->clear[0], frame->clear[1], frame->clear[2],
                               frame->clear[3]},
            };
            WGPURenderPassDepthStencilAttachment depth_attachment = {
                .view = depth,
                .depthLoadOp = WGPULoadOp_Clear,
                .depthStoreOp = WGPUStoreOp_Discard,
                .depthClearValue = 1.0f,
                .stencilLoadOp = WGPULoadOp_Undefined,
                .stencilStoreOp = WGPUStoreOp_Undefined,
            };
            WGPURenderPassDescriptor descriptor = {
                .colorAttachmentCount = 1,
                .colorAttachments = &attachment,
                .depthStencilAttachment = &depth_attachment,
            };
            pass = wgpu.CommandEncoderBeginRenderPass(encoder, &descriptor);
        }
        uint32_t cut[4] = {0, 0, across, down};
        if (segment->count == 0 || segment->casts == 2 ||
            (segment->cut && !graphics_cut_pixels(segment, across, down, cut))) {
            continue;
        }
        int draw = graphics_draw_of(segment);
        WGPURenderPipeline *pipeline = &(art ? gpu.art_kinds : gpu.kinds)[draw][segment->kind];
        if (*pipeline == NULL) {
            *pipeline = graphics_pipeline(segment->kind, draw, art ? 1 : GRAPHICS_SAMPLES);
        }
        wgpu.RenderPassEncoderSetScissorRect(pass, cut[0], cut[1], cut[2], cut[3]);
        wgpu.RenderPassEncoderSetPipeline(pass, *pipeline);
        uint32_t offset = (uint32_t)(segment->view * GRAPHICS_VIEW_FLOATS * sizeof(float));
        wgpu.RenderPassEncoderSetBindGroup(pass, 0, gpu.group, 1, &offset);
        graphics_draw_segment(pass, segment);
    }
    if (pass != NULL) {
        wgpu.RenderPassEncoderEnd(pass);
        wgpu.RenderPassEncoderRelease(pass);
    }
    if (art || limited) {
        WGPURenderPassColorAttachment attachment = {
            .view = view,
            .depthSlice = WGPU_DEPTH_SLICE_UNDEFINED,
            .loadOp = WGPULoadOp_Clear,
            .storeOp = WGPUStoreOp_Store,
            .clearValue = {graphics_canvas.border[0], graphics_canvas.border[1],
                           graphics_canvas.border[2], 1.0},
        };
        WGPURenderPassDescriptor descriptor = {.colorAttachmentCount = 1,
                                               .colorAttachments = &attachment};
        WGPURenderPassEncoder pass = wgpu.CommandEncoderBeginRenderPass(encoder, &descriptor);
        const double whole[4] = {0, 0, gpu.width, gpu.height};
        const double *place = art ? graphics_canvas.place : whole;
        if (place[2] >= 1.0 && place[3] >= 1.0 && place[0] + place[2] <= gpu.width + 0.5 &&
            place[1] + place[3] <= gpu.height + 0.5) {
            wgpu.RenderPassEncoderSetViewport(pass, (float)place[0], (float)place[1],
                                              (float)fmin(place[2], gpu.width - place[0]),
                                              (float)fmin(place[3], gpu.height - place[1]), 0.0f,
                                              1.0f);
            wgpu.RenderPassEncoderSetPipeline(pass, art ? gpu.blit : gpu.smooth_blit);
            wgpu.RenderPassEncoderSetBindGroup(pass, 0, gpu.blit_group, 0, NULL);
            wgpu.RenderPassEncoderDraw(pass, 3, 1, 0, 0);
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
    if (limited) {
        wgpu.TextureViewRelease(shown);
    }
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

// ----- Storage (`save`, `load`, `remove`) ---------------------------------------------

// The app's data folder: DESTRIER_APP_DATA when set, else a folder named
// after the app's title in the system's place for app data.
static char graphics_data_folder[PATH_MAX];

static void graphics_find_data_folder(const char *title) {
    const char *given = getenv("DESTRIER_APP_DATA");
    char name[256];
    size_t length = 0;
    for (const char *at = title; *at != '\0' && length < sizeof name - 1; at++) {
        name[length++] = *at == '/' || *at == '\\' ? '-' : *at;
    }
    name[length] = '\0';
    if (length == 0 || strcmp(name, ".") == 0 || strcmp(name, "..") == 0) {
        snprintf(name, sizeof name, "Destrier");
    }
    const char *home = getenv("HOME");
    if (given != NULL && given[0] != '\0') {
        snprintf(graphics_data_folder, sizeof graphics_data_folder, "%s", given);
    } else {
#ifdef __APPLE__
        snprintf(graphics_data_folder, sizeof graphics_data_folder,
                 "%s/Library/Application Support/%s", home != NULL ? home : ".", name);
#else
        const char *data = getenv("XDG_DATA_HOME");
        if (data != NULL && data[0] == '/') {
            snprintf(graphics_data_folder, sizeof graphics_data_folder, "%s/%s", data, name);
        } else {
            snprintf(graphics_data_folder, sizeof graphics_data_folder, "%s/.local/share/%s",
                     home != NULL ? home : ".", name);
        }
#endif
    }
}

// The file kept for `key`: its bytes other than letters, digits, "-" and
// "_" written as "%xx", so that any key names one file of the folder.
static void graphics_data_path(char *out, size_t room, const char *key, int64_t length) {
    size_t at = (size_t)snprintf(out, room, "%s/", graphics_data_folder);
    for (int64_t index = 0; index < length && at + 4 < room; index++) {
        unsigned char byte = (unsigned char)key[index];
        if ((byte >= 'a' && byte <= 'z') || (byte >= 'A' && byte <= 'Z') ||
            (byte >= '0' && byte <= '9') || byte == '-' || byte == '_') {
            out[at++] = (char)byte;
        } else {
            at += (size_t)snprintf(out + at, room - at, "%%%02x", byte);
        }
    }
    out[at] = '\0';
}

static void graphics_make_folder(const char *folder) {
    char path[PATH_MAX];
    snprintf(path, sizeof path, "%s", folder);
    for (char *at = path + 1; *at != '\0'; at++) {
        if (*at == '/') {
            *at = '\0';
            mkdir(path, 0755);
            *at = '/';
        }
    }
    mkdir(path, 0755);
}

// Writes `value` for `key`: into a new file, then renamed over the old one,
// so that a crash leaves the old value or the new one, never half of one.
// Gives 0, or the error that kept it from being written.
static int graphics_store(const char *key, int64_t key_length, const char *value, int64_t length) {
    char path[PATH_MAX], temporary[PATH_MAX + 32];
    graphics_make_folder(graphics_data_folder);
    graphics_data_path(path, sizeof path, key, key_length);
    snprintf(temporary, sizeof temporary, "%s.%d.new", path, (int)getpid());
    FILE *file = fopen(temporary, "wb");
    if (file == NULL) {
        int problem = errno;
        fprintf(stderr, "graphics: cannot save in %s: %s\n", graphics_data_folder, strerror(problem));
        return problem != 0 ? problem : EIO;
    }
    bool written = fwrite(value, 1, (size_t)length, file) == (size_t)length;
    written = fflush(file) == 0 && written;
    written = fsync(fileno(file)) == 0 && written;
    written = fclose(file) == 0 && written;
    if (!written || rename(temporary, path) != 0) {
        int problem = errno;
        fprintf(stderr, "graphics: cannot save in %s: %s\n", graphics_data_folder, strerror(problem));
        unlink(temporary);
        return problem != 0 ? problem : EIO;
    }
    return 0;
}

// ----- Files given to the app (`on_drop`, file dialogs) --------------------------------

// The file at `path` as the program reads given files (`picked_files`):
// "name<TAB>path<TAB>base64" (tabs and line breaks in the name and path made
// spaces). NULL when it cannot be read (a folder, a missing file).
static char *graphics_file_line(const char *path) {
    FILE *file = fopen(path, "rb");
    if (file == NULL) {
        return NULL;
    }
    struct stat about;
    if (fstat(fileno(file), &about) != 0 || !S_ISREG(about.st_mode)) {
        fclose(file);
        return NULL;
    }
    char chunk[65536];
    size_t read;
    char *gathered = NULL;
    size_t length = 0;
    while ((read = fread(chunk, 1, sizeof chunk, file)) > 0) {
        gathered = realloc(gathered, length + read);
        memcpy(gathered + length, chunk, read);
        length += read;
    }
    fclose(file);
    String *bytes = destrier_string_new(gathered != NULL ? gathered : "", (int64_t)length);
    free(gathered);
    String *encoded = destrier_bytes_to_base64(bytes, 0);
    destrier_release(bytes);
    const char *name = path;
    for (const char *at = path; *at != '\0'; at++) {
#ifdef DESTRIER_WINDOWS
        if (*at == '/' || *at == '\\') {
#else
        if (*at == '/') {
#endif
            name = at + 1;
        }
    }
    size_t path_length = strlen(path);
    char *line = malloc(path_length * 2 + (size_t)encoded->length + 4);
    size_t at = 0;
    for (const char *from = name; *from != '\0'; from++) {
        line[at++] = *from == '\t' || *from == '\n' || *from == '\r' ? ' ' : *from;
    }
    line[at++] = '\t';
    for (const char *from = path; *from != '\0'; from++) {
        line[at++] = *from == '\t' || *from == '\n' || *from == '\r' ? ' ' : *from;
    }
    line[at++] = '\t';
    memcpy(line + at, encoded->bytes, (size_t)encoded->length);
    at += (size_t)encoded->length;
    line[at] = '\0';
    destrier_release(encoded);
    return line;
}

// The files of a drop, gathered until it is complete (paths, `\n` after
// each).
static char *graphics_dropped = NULL;
static size_t graphics_dropped_length = 0;

static void graphics_drop_add(const char *path) {
    size_t length = strlen(path);
    graphics_dropped = realloc(graphics_dropped, graphics_dropped_length + length + 2);
    memcpy(graphics_dropped + graphics_dropped_length, path, length);
    graphics_dropped_length += length;
    graphics_dropped[graphics_dropped_length++] = '\n';
    graphics_dropped[graphics_dropped_length] = '\0';
}

// Sends the drop of the files gathered, let go at `x`, `y` (logical
// pixels): "drop x y", then a line per file that could be read.
static void graphics_drop_send(double x, double y) {
    if (graphics_dropped == NULL) {
        return;
    }
    size_t room = 96;
    char *event = malloc(room);
    size_t length = (size_t)snprintf(event, room, "drop\n%.9g\n%.9g\n", x, y);
    char *path = graphics_dropped;
    bool first = true;
    while (*path != '\0') {
        char *end = strchr(path, '\n');
        *end = '\0';
        char *line = graphics_file_line(path);
        if (line != NULL) {
            size_t line_length = strlen(line);
            event = realloc(event, length + line_length + 2);
            if (!first) {
                event[length++] = '\n';
            }
            memcpy(event + length, line, line_length);
            length += line_length;
            event[length] = '\0';
            first = false;
            free(line);
        }
        path = end + 1;
    }
    free(graphics_dropped);
    graphics_dropped = NULL;
    graphics_dropped_length = 0;
    graphics_send(event);
    free(event);
}

// ----- Timers (`after`, `App.every`) ------------------------------------------------

// The timers of `after` waiting (by number) and the repeating timers of
// `App.every` (by milliseconds), each with when it is due, in milliseconds
// of `graphics_now`.
typedef struct GraphicsTimer {
    long long key;
    double due;
} GraphicsTimer;

static GraphicsTimer *graphics_afters = NULL;
static size_t graphics_after_count = 0;
static GraphicsTimer graphics_periods[64];
static size_t graphics_period_count = 0;
// An app captured off screen keeps its own time: 1/60 s a frame.
static double graphics_captured_time = -1.0;

static double graphics_now(void) {
    if (graphics_captured_time >= 0) {
        return graphics_captured_time;
    }
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    return (double)now.tv_sec * 1000.0 + (double)now.tv_nsec / 1e6;
}

// The repeating timers become those of `list` ("1000,30000"): those kept
// keep their rate, new ones start now.
static void graphics_set_periods(const char *list, size_t length) {
    GraphicsTimer kept[64];
    size_t count = 0;
    double now = graphics_now();
    size_t at = 0;
    while (at < length && count < 64) {
        long long period = 0;
        while (at < length && list[at] >= '0' && list[at] <= '9') {
            period = period * 10 + (list[at] - '0');
            at++;
        }
        at++;
        if (period <= 0) {
            continue;
        }
        double due = now + (double)period;
        for (size_t index = 0; index < graphics_period_count; index++) {
            if (graphics_periods[index].key == period) {
                due = graphics_periods[index].due;
            }
        }
        kept[count++] = (GraphicsTimer){period, due};
    }
    memcpy(graphics_periods, kept, sizeof(GraphicsTimer) * count);
    graphics_period_count = count;
}

// Sends the timers due by now, the earliest first; gives whether any was.
// A repeating timer's next tick is a period after the last one was due,
// or a period from now when it fell behind (no burst after the app was
// hidden or busy).
static void graphics_send(const char *event);

static bool graphics_fire_timers(void) {
    bool fired = false;
    for (;;) {
        double now = graphics_now();
        double soonest = now + 1;
        int after = -1, period = -1;
        for (size_t index = 0; index < graphics_after_count; index++) {
            if (graphics_afters[index].due <= now && graphics_afters[index].due < soonest) {
                soonest = graphics_afters[index].due;
                after = (int)index;
                period = -1;
            }
        }
        for (size_t index = 0; index < graphics_period_count; index++) {
            if (graphics_periods[index].due <= now && graphics_periods[index].due < soonest) {
                soonest = graphics_periods[index].due;
                period = (int)index;
                after = -1;
            }
        }
        char event[64];
        if (after >= 0) {
            snprintf(event, sizeof event, "timer\n%lld", graphics_afters[after].key);
            graphics_afters[after] = graphics_afters[--graphics_after_count];
        } else if (period >= 0) {
            GraphicsTimer *timer = &graphics_periods[period];
            snprintf(event, sizeof event, "tick\n%lld", timer->key);
            timer->due += (double)timer->key;
            if (timer->due <= now) {
                timer->due = now + (double)timer->key;
            }
        } else {
            return fired;
        }
        graphics_send(event);
        fired = true;
    }
}

// The fetches running beside the app (`fetch`), each on a thread of its
// own: how many run, and their answers as events ("fetched number status
// text"), waiting for the loop to send them.
static bool graphics_window_open;
// What `quit` and `title` asked for since the last frame.
static bool graphics_asked_quit = false;
static char *graphics_asked_title = NULL;
static void graphics_answer_later(char *event);
static pthread_mutex_t graphics_fetch_lock = PTHREAD_MUTEX_INITIALIZER;
static char **graphics_answers = NULL;
static size_t graphics_answer_count = 0;
static int graphics_fetching = 0;

typedef struct {
    long long number;
    // "METHOD URL", then a header a line.
    char *asked;
    char *body;
    size_t body_length;
    // A download: the body in base64, in a "downloaded" event.
    bool download;
} GraphicsFetch;

// The event of a fetch's answer: its status and body, or status 0 and why
// there is none.
static char *graphics_fetch_answer(GraphicsFetch *fetch) {
    char *line_end = strchr(fetch->asked, '\n');
    size_t line_length = line_end != NULL ? (size_t)(line_end - fetch->asked) : strlen(fetch->asked);
    char *space = memchr(fetch->asked, ' ', line_length);
    if (space == NULL) {
        space = fetch->asked + line_length;
    }
    String *method = destrier_string_new(fetch->asked, (int64_t)(space - fetch->asked));
    const char *url_start = space < fetch->asked + line_length ? space + 1 : space;
    String *url = destrier_string_new(url_start, (int64_t)(fetch->asked + line_length - url_start));
    String *headers = string_from_c(line_end != NULL ? line_end + 1 : "");
    String *body = destrier_string_new(fetch->body, (int64_t)fetch->body_length);
    String *problem = NULL;
    // Thirty seconds (a Destrier Int: shifted, low bit clear).
    String *answer = destrier_http(method, url, headers, body, 30000 << 1, &problem);
    destrier_release(method);
    destrier_release(url);
    destrier_release(headers);
    destrier_release(body);
    char *event;
    if (answer == NULL) {
        const char *why = problem != NULL ? problem->bytes : "no answer";
        event = malloc(strlen(why) + 64);
        sprintf(event, "%s\n%lld\n0\n%s", fetch->download ? "downloaded" : "fetched",
                fetch->number, why);
    } else {
        // "status line\nheaders\n\nbody": the status, then the body.
        const char *split = strstr(answer->bytes, "\n\n");
        const char *text = split != NULL ? split + 2 : answer->bytes + answer->length;
        size_t length = (size_t)(answer->bytes + answer->length - text);
        int status = atoi(answer->bytes);
        String *encoded = NULL;
        if (fetch->download) {
            String *bytes = destrier_string_new(text, (int64_t)length);
            encoded = destrier_bytes_to_base64(bytes, 0);
            destrier_release(bytes);
            text = encoded->bytes;
            length = (size_t)encoded->length;
        }
        event = malloc(length + 64);
        int head = sprintf(event, "%s\n%lld\n%d\n", fetch->download ? "downloaded" : "fetched",
                           fetch->number, status);
        memcpy(event + head, text, length);
        event[head + (int)length] = '\0';
        if (encoded != NULL) {
            destrier_release(encoded);
        }
        destrier_release(answer);
    }
    if (problem != NULL) {
        destrier_release(problem);
    }
    free(fetch->asked);
    free(fetch->body);
    free(fetch);
    return event;
}

static void *graphics_reap(void *argument) {
    pid_t child = *(pid_t *)argument;
    free(argument);
    waitpid(child, NULL, 0);
    return NULL;
}

static void *graphics_fetch_thread(void *argument) {
    char *event = graphics_fetch_answer(argument);
    pthread_mutex_lock(&graphics_fetch_lock);
    graphics_answers = realloc(graphics_answers, sizeof(char *) * (graphics_answer_count + 1));
    graphics_answers[graphics_answer_count++] = event;
    graphics_fetching--;
    pthread_mutex_unlock(&graphics_fetch_lock);
    return NULL;
}

// The work of `work` waiting for a thread, by number, and the threads
// working: at most one for each core.
static int64_t *graphics_work = NULL;
static size_t graphics_work_count = 0;
static int graphics_workers = 0;

static void *graphics_work_thread(void *argument) {
    (void)argument;
    prepare_thread_stack();
    serial_thread = true;
    pthread_mutex_lock(&graphics_fetch_lock);
    while (graphics_work_count > 0) {
        int64_t number = graphics_work[0];
        graphics_work_count--;
        memmove(graphics_work, graphics_work + 1, graphics_work_count * sizeof(int64_t));
        pthread_mutex_unlock(&graphics_fetch_lock);
        work_run(number);
        char *event = malloc(48);
        snprintf(event, 48, "worked\n%lld", (long long)number);
        // The last thing: the app's thread then takes the count of threads
        // back (sharing_end), and this one touches no value of the app.
        graphics_answer_later(event);
        pthread_mutex_lock(&graphics_fetch_lock);
        graphics_fetching--;
    }
    graphics_workers--;
    pthread_mutex_unlock(&graphics_fetch_lock);
    serial_thread_end();
    return NULL;
}

// Does the work asked for as `number`: beside the window, or at once off
// screen, where its message comes before the next frame.
static void graphics_work_start(int64_t number) {
    if (graphics_window_open) {
        ensure_pool();
        // Until its answer is sent (graphics_send_answers).
        sharing_begin();
        pthread_mutex_lock(&graphics_fetch_lock);
        graphics_work = realloc(graphics_work, sizeof(int64_t) * (graphics_work_count + 1));
        graphics_work[graphics_work_count++] = number;
        graphics_fetching++;
        bool more = graphics_workers < thread_count || graphics_workers == 0;
        graphics_workers += more ? 1 : 0;
        pthread_mutex_unlock(&graphics_fetch_lock);
        if (!more) {
            return;
        }
        pthread_attr_t attributes;
        pthread_attr_init(&attributes);
        pthread_attr_setstacksize(&attributes, (size_t)256 * 1024 * 1024);
        pthread_attr_setdetachstate(&attributes, PTHREAD_CREATE_DETACHED);
        pthread_t thread;
        int made = pthread_create(&thread, &attributes, graphics_work_thread, NULL);
        pthread_attr_destroy(&attributes);
        if (made == 0) {
            return;
        }
        pthread_mutex_lock(&graphics_fetch_lock);
        graphics_workers--;
        bool taken = graphics_workers > 0;  // by a thread already working
        if (!taken) {
            graphics_work_count--;
            graphics_fetching--;
        }
        pthread_mutex_unlock(&graphics_fetch_lock);
        if (taken) {
            return;
        }
        sharing_end();
    }
    char event[48];
    snprintf(event, sizeof event, "worked\n%lld", (long long)number);
    graphics_send(event);
}

// Starts a fetch: on a thread of its own when a window is open; at once
// off screen (captures, tests), where its answer comes before the next
// frame.
static void graphics_fetch(long long number, const char *asked, size_t asked_length,
                           const char *body, size_t body_length, bool download) {
    GraphicsFetch *fetch = malloc(sizeof(GraphicsFetch));
    fetch->number = number;
    fetch->download = download;
    fetch->asked = strndup(asked, asked_length);
    fetch->body = malloc(body_length + 1);
    memcpy(fetch->body, body, body_length);
    fetch->body[body_length] = '\0';
    fetch->body_length = body_length;
    if (graphics_window_open) {
        pthread_mutex_lock(&graphics_fetch_lock);
        graphics_fetching++;
        pthread_mutex_unlock(&graphics_fetch_lock);
        pthread_t thread;
        if (pthread_create(&thread, NULL, graphics_fetch_thread, fetch) == 0) {
            pthread_detach(thread);
            return;
        }
        pthread_mutex_lock(&graphics_fetch_lock);
        graphics_fetching--;
        pthread_mutex_unlock(&graphics_fetch_lock);
    }
    char *event = graphics_fetch_answer(fetch);
    graphics_send(event);
    free(event);
}

// ----- Video and audio (`media_play` ...) --------------------------------------------
//
// Each player decodes its file with the `ffmpeg` program: one process
// writes the pictures (640 by 360, letterboxed, 30 a second, RGBA) to a
// pipe, another the sound (48 kHz stereo, 16-bit). A thread reads each:
// the sound goes to an SDL audio stream of its own, and its clock (what was
// heard) times the pictures; without sound, the wall clock does. Paused,
// the threads stop reading, and ffmpeg waits on its full pipe. A seek
// starts the processes again from there. `ffprobe` gives the length.
// DESTRIER_FFMPEG names the folder holding them; else the program's own
// folder (an app bundle's), else the PATH.

#define MEDIA_WIDTH 640
#define MEDIA_HEIGHT 360
#define MEDIA_RATE 48000
#define MEDIA_FRAME_BYTES ((size_t)MEDIA_WIDTH * MEDIA_HEIGHT * 4)

typedef struct GraphicsMedia {
    char *id;
    char *url;
    bool video;
    pthread_mutex_t lock;
    // Asked by the app.
    bool playing;
    // Seconds of the file where the processes started, and the processes.
    double from;
    pid_t video_child, audio_child;
    int video_pipe, audio_pipe;
    pthread_t video_thread, audio_thread;
    bool threads_running;
    bool stopping;
    // The clock without sound: milliseconds played before the last start,
    // and when it started (or -1 when paused).
    double wall_played, wall_started;
    // The sound: its stream, the bytes put in, whether any came, and
    // whether it ended.
    void *stream;
    int64_t pushed;
    bool sound;
    bool sound_ended;
    // The pictures: the last one shown and how many came; whether they
    // ended.
    unsigned char *front;
    int64_t frames;
    bool pictures_ended;
    double duration;
    char problem[256];
    // Its place in the atlas, the atlas's generation then, and the picture
    // copied there.
    GraphicsImage image;
    int32_t generation;
    int64_t copied;
    // What the app was last told.
    double told_at;
    int told_state;
} GraphicsMedia;

static GraphicsMedia **graphics_medias = NULL;
static size_t graphics_media_count = 0;

static struct {
    bool loaded;
    bool (*InitSubSystem)(uint32_t flags);
    void *(*OpenAudioDeviceStream)(uint32_t device, const void *spec, void *callback,
                                   void *data);
    bool (*PutAudioStreamData)(void *stream, const void *data, int length);
    int (*GetAudioStreamQueued)(void *stream);
    bool (*ResumeAudioStreamDevice)(void *stream);
    bool (*PauseAudioStreamDevice)(void *stream);
    bool (*ClearAudioStream)(void *stream);
    void (*DestroyAudioStream)(void *stream);
} media_sdl;

// The SDL audio functions, once; false when there are none (off screen,
// no SDL).
static bool graphics_media_sound_ready(void) {
    if (media_sdl.loaded) {
        return media_sdl.OpenAudioDeviceStream != NULL;
    }
    media_sdl.loaded = true;
    if (!graphics_window_open) {
        return false;
    }
    static const char *const names[] = {"libSDL3.so.0", "libSDL3.so", "libSDL3.0.dylib",
                                        "libSDL3.dylib", "SDL3.dll", "SDL3.framework/SDL3", NULL};
    void *library = graphics_open(names);
    if (library == NULL) {
        return false;
    }
    *(void **)&media_sdl.InitSubSystem = dlsym(library, "SDL_InitSubSystem");
    *(void **)&media_sdl.PutAudioStreamData = dlsym(library, "SDL_PutAudioStreamData");
    *(void **)&media_sdl.GetAudioStreamQueued = dlsym(library, "SDL_GetAudioStreamQueued");
    *(void **)&media_sdl.ResumeAudioStreamDevice = dlsym(library, "SDL_ResumeAudioStreamDevice");
    *(void **)&media_sdl.PauseAudioStreamDevice = dlsym(library, "SDL_PauseAudioStreamDevice");
    *(void **)&media_sdl.ClearAudioStream = dlsym(library, "SDL_ClearAudioStream");
    *(void **)&media_sdl.DestroyAudioStream = dlsym(library, "SDL_DestroyAudioStream");
    void *open = dlsym(library, "SDL_OpenAudioDeviceStream");
    if (media_sdl.InitSubSystem == NULL || media_sdl.PutAudioStreamData == NULL ||
        media_sdl.GetAudioStreamQueued == NULL || media_sdl.ResumeAudioStreamDevice == NULL ||
        media_sdl.PauseAudioStreamDevice == NULL || media_sdl.ClearAudioStream == NULL ||
        media_sdl.DestroyAudioStream == NULL || open == NULL ||
        !media_sdl.InitSubSystem(0x10u /* SDL_INIT_AUDIO */)) {
        return false;
    }
    *(void **)&media_sdl.OpenAudioDeviceStream = open;
    return true;
}

// The path of the program `name` (ffmpeg, ffprobe) into `path`.
static void graphics_media_tool(const char *name, char *path, size_t size) {
#ifdef DESTRIER_WINDOWS
    char named[64];
    snprintf(named, sizeof named, "%s.exe", name);
    name = named;
#endif
    const char *given = getenv("DESTRIER_FFMPEG");
    if (given != NULL && given[0] != '\0') {
        snprintf(path, size, "%s/%s", given, name);
        return;
    }
    char folders[8192] = "";
    program_library_folders(folders, sizeof folders);
    char *rest = folders;
    for (char *folder = strsep(&rest, DESTRIER_LIST_SEPARATOR); folder != NULL;
         folder = strsep(&rest, DESTRIER_LIST_SEPARATOR)) {
        if (folder[0] == '\0') {
            continue;
        }
        snprintf(path, size, "%s/%s", folder, name);
        if (access(path, X_OK) == 0) {
            return;
        }
    }
    snprintf(path, size, "%s", name);
}

// Starts `arguments[0]` with its output on a pipe (its errors dropped):
// the reading end, or -1.
#ifdef DESTRIER_WINDOWS
// On Windows: one command line, each argument quoted, the process's handle
// kept as its pid_t, and the pipe's end as a C runtime descriptor.
static int graphics_media_spawn(char *const arguments[], pid_t *child) {
    size_t room = 1;
    for (char *const *argument = arguments; *argument != NULL; argument++) {
        room += strlen(*argument) * 2 + 3;
    }
    char *line = malloc(room);
    size_t at = 0;
    for (char *const *argument = arguments; *argument != NULL; argument++) {
        if (at > 0) {
            line[at++] = ' ';
        }
        line[at++] = '"';
        for (const char *letter = *argument; *letter != '\0'; letter++) {
            if (*letter == '"' || *letter == '\\') {
                line[at++] = '\\';
            }
            line[at++] = *letter;
        }
        line[at++] = '"';
    }
    line[at] = '\0';
    SECURITY_ATTRIBUTES inherited = {sizeof inherited, NULL, TRUE};
    HANDLE reading, writing;
    if (!CreatePipe(&reading, &writing, &inherited, 0)) {
        free(line);
        return -1;
    }
    SetHandleInformation(reading, HANDLE_FLAG_INHERIT, 0);
    HANDLE nothing = CreateFileA("NUL", GENERIC_READ | GENERIC_WRITE, 0, &inherited,
                                 OPEN_EXISTING, 0, NULL);
    STARTUPINFOA start;
    memset(&start, 0, sizeof start);
    start.cb = sizeof start;
    start.dwFlags = STARTF_USESTDHANDLES;
    start.hStdInput = nothing;
    start.hStdOutput = writing;
    start.hStdError = nothing;
    PROCESS_INFORMATION started;
    BOOL made = CreateProcessA(NULL, line, NULL, NULL, TRUE, CREATE_NO_WINDOW, NULL, NULL,
                               &start, &started);
    free(line);
    CloseHandle(writing);
    CloseHandle(nothing);
    if (!made) {
        CloseHandle(reading);
        return -1;
    }
    CloseHandle(started.hThread);
    *child = (pid_t)(intptr_t)started.hProcess;
    return _open_osfhandle((intptr_t)reading, 0x8000 /* _O_BINARY */);
}
#else
static int graphics_media_spawn(char *const arguments[], pid_t *child) {
    int ends[2];
    if (pipe(ends) != 0) {
        return -1;
    }
    posix_spawn_file_actions_t actions;
    posix_spawn_file_actions_init(&actions);
    posix_spawn_file_actions_adddup2(&actions, ends[1], 1);
    posix_spawn_file_actions_addopen(&actions, 2, "/dev/null", O_WRONLY, 0);
    posix_spawn_file_actions_addopen(&actions, 0, "/dev/null", O_RDONLY, 0);
    posix_spawn_file_actions_addclose(&actions, ends[0]);
    extern char **environ;
    int failed = posix_spawnp(child, arguments[0], &actions, NULL, arguments, environ);
    posix_spawn_file_actions_destroy(&actions);
    close(ends[1]);
    if (failed != 0) {
        close(ends[0]);
        return -1;
    }
    return ends[0];
}
#endif

// Reads `length` bytes, all or none: false at the end.
static bool graphics_media_read(int pipe_end, unsigned char *into, size_t length) {
    size_t got = 0;
    while (got < length) {
        ssize_t read_now = read(pipe_end, into + got, length - got);
        if (read_now < 0 && errno == EINTR) {
            continue;
        }
        if (read_now <= 0) {
            return false;
        }
        got += (size_t)read_now;
    }
    return true;
}

// Seconds played: by the sound heard when there is sound, else by the
// wall clock. Under the player's lock.
static double graphics_media_clock(GraphicsMedia *media) {
    if (media->sound && media->stream != NULL) {
        int queued = media_sdl.GetAudioStreamQueued(media->stream);
        int64_t heard = media->pushed - (queued > 0 ? queued : 0);
        return media->from + (double)heard / (MEDIA_RATE * 4.0);
    }
    double played = media->wall_played;
    if (media->wall_started >= 0) {
        played += graphics_now() - media->wall_started;
    }
    return media->from + played / 1000.0;
}

static void *graphics_media_pictures(void *argument) {
    GraphicsMedia *media = argument;
    unsigned char *back = malloc(MEDIA_FRAME_BYTES);
    int64_t number = 0;
    while (graphics_media_read(media->video_pipe, back, MEDIA_FRAME_BYTES)) {
        // Shown when its time comes (the first at once).
        for (;;) {
            pthread_mutex_lock(&media->lock);
            bool stopping = media->stopping;
            bool due = number == 0 ||
                       (media->playing && graphics_media_clock(media) >= media->from + number / 30.0);
            if (due && !stopping) {
                unsigned char *shown = media->front;
                media->front = back;
                back = shown != NULL ? shown : malloc(MEDIA_FRAME_BYTES);
                media->frames++;
            }
            pthread_mutex_unlock(&media->lock);
            if (stopping) {
                free(back);
                return NULL;
            }
            if (due) {
                break;
            }
            usleep(4000);
        }
        number++;
    }
    pthread_mutex_lock(&media->lock);
    media->pictures_ended = true;
    pthread_mutex_unlock(&media->lock);
    free(back);
    return NULL;
}

static void *graphics_media_sounds(void *argument) {
    GraphicsMedia *media = argument;
    unsigned char piece[8192];
    for (;;) {
        // A quarter second ahead at most.
        pthread_mutex_lock(&media->lock);
        bool stopping = media->stopping;
        bool full = media->stream != NULL &&
                    media_sdl.GetAudioStreamQueued(media->stream) > MEDIA_RATE * 4 / 4;
        bool waiting = !media->playing || full;
        pthread_mutex_unlock(&media->lock);
        if (stopping) {
            return NULL;
        }
        if (waiting) {
            usleep(10000);
            continue;
        }
        ssize_t got = read(media->audio_pipe, piece, sizeof piece);
        if (got < 0 && errno == EINTR) {
            continue;
        }
        if (got <= 0) {
            break;
        }
        // Whole frames: an odd byte waits for the next piece.
        pthread_mutex_lock(&media->lock);
        if (media->stream != NULL) {
            media_sdl.PutAudioStreamData(media->stream, piece, (int)got);
        }
        media->pushed += got;
        media->sound = true;
        pthread_mutex_unlock(&media->lock);
    }
    pthread_mutex_lock(&media->lock);
    media->sound_ended = true;
    pthread_mutex_unlock(&media->lock);
    return NULL;
}

// Stops the processes and threads of `media`.
static void graphics_media_halt(GraphicsMedia *media) {
    if (!media->threads_running) {
        return;
    }
    pthread_mutex_lock(&media->lock);
    media->stopping = true;
    pthread_mutex_unlock(&media->lock);
    if (media->video_child > 0) {
        kill(media->video_child, SIGKILL);
    }
    if (media->audio_child > 0) {
        kill(media->audio_child, SIGKILL);
    }
    if (media->video) {
        pthread_join(media->video_thread, NULL);
    }
    pthread_join(media->audio_thread, NULL);
    if (media->video_child > 0) {
        waitpid(media->video_child, NULL, 0);
        close(media->video_pipe);
    }
    if (media->audio_child > 0) {
        waitpid(media->audio_child, NULL, 0);
        close(media->audio_pipe);
    }
    media->video_child = media->audio_child = 0;
    if (media->stream != NULL) {
        media_sdl.ClearAudioStream(media->stream);
    }
    media->threads_running = false;
    media->stopping = false;
}

static void *graphics_media_nothing(void *argument) {
    return argument;
}

// Starts the processes and threads of `media` from `from` seconds.
static void graphics_media_begin(GraphicsMedia *media, double from) {
    graphics_media_halt(media);
    char ffmpeg[4096];
    graphics_media_tool("ffmpeg", ffmpeg, sizeof ffmpeg);
    char start[64];
    snprintf(start, sizeof start, "%.3f", from);
    media->from = from;
    media->pushed = 0;
    media->sound = false;
    media->sound_ended = false;
    media->pictures_ended = !media->video;
    media->wall_played = 0;
    media->wall_started = media->playing ? graphics_now() : -1;
    if (media->video) {
        char *arguments[] = {ffmpeg,  "-nostdin", "-loglevel", "error", "-ss",
                             start,   "-i",       media->url,  "-an",   "-vf",
                             "scale=640:360:force_original_aspect_ratio=decrease,"
                             "pad=640:360:(ow-iw)/2:(oh-ih)/2",
                             "-r",    "30",       "-pix_fmt",  "rgba",  "-f",
                             "rawvideo", "pipe:1", NULL};
        media->video_pipe = graphics_media_spawn(arguments, &media->video_child);
        if (media->video_pipe < 0) {
            snprintf(media->problem, sizeof media->problem,
                     "cannot start ffmpeg (%s): install it to play video and audio", ffmpeg);
            media->video_child = 0;
            return;
        }
    }
    char *arguments[] = {ffmpeg, "-nostdin", "-loglevel", "error", "-ss", start,
                         "-i",   media->url, "-vn",     "-ac",   "2",   "-ar",
                         "48000", "-f",    "s16le",     "pipe:1", NULL};
    media->audio_pipe = graphics_media_spawn(arguments, &media->audio_child);
    if (media->audio_pipe < 0) {
        snprintf(media->problem, sizeof media->problem,
                 "cannot start ffmpeg (%s): install it to play video and audio", ffmpeg);
        media->audio_child = 0;
        media->sound_ended = true;
    }
    if (media->stream == NULL && graphics_media_sound_ready()) {
        // SDL_AUDIO_S16LE, stereo.
        int spec[3] = {0x8010, 2, MEDIA_RATE};
        media->stream = media_sdl.OpenAudioDeviceStream(0xFFFFFFFFu, spec, NULL, NULL);
    }
    if (media->stream != NULL) {
        if (media->playing) {
            media_sdl.ResumeAudioStreamDevice(media->stream);
        } else {
            media_sdl.PauseAudioStreamDevice(media->stream);
        }
    }
    if (media->video) {
        pthread_create(&media->video_thread, NULL, graphics_media_pictures, media);
    }
    if (media->audio_child > 0) {
        pthread_create(&media->audio_thread, NULL, graphics_media_sounds, media);
    } else {
        // (Joined as the others are.)
        pthread_create(&media->audio_thread, NULL, graphics_media_nothing, NULL);
    }
    media->threads_running = true;
    // Off screen (tests), the first picture before the next frame.
    if (!graphics_window_open && media->video) {
        for (int tries = 0; tries < 1000; tries++) {
            pthread_mutex_lock(&media->lock);
            bool shown = media->frames > 0 || media->pictures_ended;
            pthread_mutex_unlock(&media->lock);
            if (shown) {
                break;
            }
            usleep(10000);
        }
    }
}

// The length of the file at `url` in seconds, by ffprobe; 0 when unknown.
static double graphics_media_length(const char *url) {
    char ffprobe[4096];
    graphics_media_tool("ffprobe", ffprobe, sizeof ffprobe);
    char *arguments[] = {ffprobe, "-v", "error", "-show_entries", "format=duration",
                         "-of",   "csv=p=0", (char *)url, NULL};
    pid_t child = 0;
    int pipe_end = graphics_media_spawn(arguments, &child);
    if (pipe_end < 0) {
        return 0;
    }
    char text[128] = "";
    size_t got = 0;
    ssize_t read_now;
    while (got < sizeof text - 1 && (read_now = read(pipe_end, text + got, sizeof text - 1 - got)) > 0) {
        got += (size_t)read_now;
    }
    text[got] = '\0';
    close(pipe_end);
    waitpid(child, NULL, 0);
    return strtod(text, NULL);
}

static GraphicsMedia *graphics_media_find(const char *id, size_t length) {
    for (size_t index = 0; index < graphics_media_count; index++) {
        if (strlen(graphics_medias[index]->id) == length &&
            memcmp(graphics_medias[index]->id, id, length) == 0) {
            return graphics_medias[index];
        }
    }
    return NULL;
}

// A request of the app: "play", "pause", "seek" (to `seconds`) or "stop".
// `asked` is "id\nurl\nvideo", `seconds` where to start.
static void graphics_media_command(const char *what, const char *asked, size_t length,
                                   double seconds) {
    char *copy = strndup(asked, length);
    char *rest = copy;
    char *id = strsep(&rest, "\n");
    char *url = rest != NULL ? strsep(&rest, "\n") : "";
    bool video = rest != NULL && strcmp(rest, "1") == 0;
    GraphicsMedia *media = graphics_media_find(id, strlen(id));
    if (media == NULL) {
        if (strcmp(what, "play") != 0 && strcmp(what, "seek") != 0) {
            free(copy);
            return;
        }
        media = calloc(1, sizeof(GraphicsMedia));
        media->id = strdup(id);
        media->url = strdup(url);
        media->video = video;
        media->wall_started = -1;
        media->told_state = -1;
        pthread_mutex_init(&media->lock, NULL);
        media->duration = graphics_media_length(url);
        graphics_medias = realloc(graphics_medias, sizeof(GraphicsMedia *) * (graphics_media_count + 1));
        graphics_medias[graphics_media_count++] = media;
    }
    if (strcmp(what, "play") == 0) {
        bool ended = media->threads_running && media->pictures_ended && media->sound_ended;
        pthread_mutex_lock(&media->lock);
        bool was = media->playing;
        media->playing = true;
        if (!was && media->wall_started < 0) {
            media->wall_started = graphics_now();
        }
        pthread_mutex_unlock(&media->lock);
        if (!media->threads_running || ended) {
            graphics_media_begin(media, ended ? 0 : media->from);
        } else if (media->stream != NULL) {
            media_sdl.ResumeAudioStreamDevice(media->stream);
        }
    } else if (strcmp(what, "pause") == 0) {
        pthread_mutex_lock(&media->lock);
        if (media->playing && media->wall_started >= 0) {
            media->wall_played += graphics_now() - media->wall_started;
        }
        media->wall_started = -1;
        media->playing = false;
        pthread_mutex_unlock(&media->lock);
        if (media->stream != NULL) {
            media_sdl.PauseAudioStreamDevice(media->stream);
        }
    } else if (strcmp(what, "seek") == 0) {
        graphics_media_begin(media, seconds < 0 ? 0 : seconds);
    } else if (strcmp(what, "stop") == 0) {
        graphics_media_halt(media);
        pthread_mutex_lock(&media->lock);
        media->playing = false;
        media->wall_started = -1;
        media->from = 0;
        pthread_mutex_unlock(&media->lock);
    }
    media->told_at = -1e9;
    free(copy);
}

// The picture of the player `id` in the atlas, copied when a new one came;
// NULL before the first.
static const GraphicsImage *graphics_media_image(const char *id, size_t length) {
    GraphicsMedia *media = graphics_media_find(id, length);
    if (media == NULL) {
        return NULL;
    }
    pthread_mutex_lock(&media->lock);
    if (media->front == NULL) {
        pthread_mutex_unlock(&media->lock);
        return NULL;
    }
    if (media->image.width == 0 || media->generation != graphics_atlas.generation) {
        int32_t x = 0, y = 0, layer = 0;
        graphics_atlas_place(MEDIA_WIDTH, MEDIA_HEIGHT, &x, &y, &layer);
        media->image = (GraphicsImage){
            .x = x, .y = y, .width = MEDIA_WIDTH, .height = MEDIA_HEIGHT, .layer = layer};
        media->generation = graphics_atlas.generation;
        media->copied = -1;
    }
    if (media->copied != media->frames) {
        graphics_atlas_copy(media->front, MEDIA_WIDTH, MEDIA_HEIGHT, media->image.x,
                            media->image.y, media->image.layer);
        media->copied = media->frames;
    }
    pthread_mutex_unlock(&media->lock);
    return &media->image;
}

// Tells the app how each player is doing, when it changed or each quarter
// second while it plays ("media id state position duration problem",
// state 0 paused, 1 playing, 2 ended); whether a player shows a new
// picture (to draw again).
static bool graphics_media_tell(void) {
    bool drawn = false;
    for (size_t index = 0; index < graphics_media_count; index++) {
        GraphicsMedia *media = graphics_medias[index];
        pthread_mutex_lock(&media->lock);
        bool ended = media->threads_running && media->pictures_ended && media->sound_ended &&
                     (media->stream == NULL || !media->sound ||
                      media_sdl.GetAudioStreamQueued(media->stream) <= 0);
        if (ended && media->playing) {
            media->playing = false;
            if (media->wall_started >= 0) {
                media->wall_played += graphics_now() - media->wall_started;
            }
            media->wall_started = -1;
        }
        int state = ended ? 2 : media->playing ? 1 : 0;
        double position = graphics_media_clock(media);
        if (media->duration > 0 && position > media->duration) {
            position = media->duration;
        }
        drawn = drawn || (media->video && media->copied != media->frames && media->front != NULL);
        double now = graphics_now();
        bool tell = state != media->told_state || (state == 1 && now - media->told_at >= 250);
        char event[512];
        if (tell) {
            snprintf(event, sizeof event, "media\n%s\n%d\n%.3f\n%.3f\n%s", media->id, state,
                     position, media->duration, media->problem);
            media->told_state = state;
            media->told_at = now;
        }
        pthread_mutex_unlock(&media->lock);
        if (tell) {
            graphics_send(event);
            drawn = true;
        }
    }
    return drawn;
}

// Whether a player plays (the loop then wakes often).
static bool graphics_media_playing(void) {
    for (size_t index = 0; index < graphics_media_count; index++) {
        if (graphics_medias[index]->playing) {
            return true;
        }
    }
    return false;
}

// Opens `url` (a web page, `mailto:` or `tel:`, checked by `opens` in
// graphics.dst) with the system's opener, as its own argument, never
// through a shell. DESTRIER_OPEN_CAPTURE names a file that gets the URL, a
// line each, instead (tests).
static void graphics_open_url(const char *url, size_t length) {
    char *copied = strndup(url, length);
    const char *capture = getenv("DESTRIER_OPEN_CAPTURE");
    if (capture != NULL && capture[0] != '\0') {
        FILE *file = fopen(capture, "a");
        if (file != NULL) {
            fprintf(file, "%s\n", copied);
            fclose(file);
        }
    } else if (graphics_window_open && graphics_phone) {
        if (sdl.OpenURL == NULL || !sdl.OpenURL(copied)) {
            fprintf(stderr, "graphics: cannot open %s\n", copied);
        }
    } else if (graphics_window_open) {
#ifdef DESTRIER_WINDOWS
        // ShellExecute's answer above 32 is success.
        if ((intptr_t)ShellExecuteA(NULL, "open", copied, NULL, NULL, 1) <= 32) {
            fprintf(stderr, "graphics: cannot open %s\n", copied);
        }
#else
#ifdef __APPLE__
        char *arguments[] = {"open", copied, NULL};
#else
        char *arguments[] = {"xdg-open", copied, NULL};
#endif
        extern char **environ;
        pid_t child;
        if (posix_spawnp(&child, arguments[0], NULL, NULL, arguments, environ) == 0) {
            // Reaped on a thread of its own, so that no zombie is left.
            pthread_t reaper;
            pid_t *kept = malloc(sizeof(pid_t));
            *kept = child;
            if (pthread_create(&reaper, NULL, graphics_reap, kept) == 0) {
                pthread_detach(reaper);
            } else {
                free(kept);
            }
        } else {
            fprintf(stderr, "graphics: cannot open %s: no `%s` here\n", copied, arguments[0]);
        }
#endif
    }
    free(copied);
}

// Sends the answers of the fetches that came back; whether there were
// any.
static bool graphics_send_answers(void) {
    pthread_mutex_lock(&graphics_fetch_lock);
    char **answers = graphics_answers;
    size_t count = graphics_answer_count;
    graphics_answers = NULL;
    graphics_answer_count = 0;
    pthread_mutex_unlock(&graphics_fetch_lock);
    for (size_t index = 0; index < count; index++) {
        if (strncmp(answers[index], "worked\n", 7) == 0) {
            sharing_end();  // begun by graphics_work_start
        }
        graphics_send(answers[index]);
        free(answers[index]);
    }
    free(answers);
    return count > 0;
}

// Whether fetches run beside the app.
static bool graphics_fetches_running(void) {
    pthread_mutex_lock(&graphics_fetch_lock);
    bool running = graphics_fetching > 0 || graphics_answer_count > 0;
    pthread_mutex_unlock(&graphics_fetch_lock);
    return running;
}

// Sets the window's icon from an image's file, given as base64 (`icon`
// requests). DESTRIER_ICON_CAPTURE names a file that gets the image's
// size instead ("width height"), for tests.
static void graphics_window_icon(const char *text, size_t length) {
    String *encoded = destrier_string_new(text, (int64_t)length);
    String *bytes = destrier_bytes_from_base64(encoded);
    destrier_release(encoded);
    if (bytes == NULL) {
        return;
    }
    int width = 0, height = 0, channels = 0;
    unsigned char *pixels = NULL;
    if (bytes->length > 0 && bytes->length < INT32_MAX) {
        pixels = stbi_load_from_memory((const unsigned char *)bytes->bytes, (int)bytes->length,
                                       &width, &height, &channels, 4);
    }
    destrier_release(bytes);
    if (pixels == NULL) {
        return;
    }
    const char *capture = getenv("DESTRIER_ICON_CAPTURE");
    if (capture != NULL && capture[0] != '\0') {
        FILE *file = fopen(capture, "w");
        if (file != NULL) {
            fprintf(file, "%d %d\n", width, height);
            fclose(file);
        }
    } else if (graphics_window != NULL && sdl.CreateSurfaceFrom != NULL &&
               sdl.SetWindowIcon != NULL && sdl.DestroySurface != NULL) {
        // SDL_PIXELFORMAT_ABGR8888: the bytes R, G, B, A in order.
        void *surface = sdl.CreateSurfaceFrom(width, height, 0x16762004u, pixels, width * 4);
        if (surface != NULL) {
            sdl.SetWindowIcon(graphics_window, surface);
            sdl.DestroySurface(surface);
        }
    }
    stbi_image_free(pixels);
}

// Screen readers: the runtime's accessibility library (`destrier_access`,
// AccessKit behind four C functions) loaded as the window opens. `ui`
// tells it the window's tree ("access" requests) and gets back what a
// screen reader asks for ("access" events). DESTRIER_ACCESS_CAPTURE names
// a file that gets each tree instead, a screen reader listening from the
// start, then asking DESTRIER_ACCESS_ASK's lines (split by `;`), one at
// each turn of the loop (tests).
static struct {
    bool running;
    int (*start)(void *window);
    int (*update)(const char *text, size_t length);
    void (*focus)(int focused);
    size_t (*take)(char *buffer, size_t size);
    char *asked;
} graphics_reader;

static void graphics_access_start(void *native_window) {
    static const char *const names[] = {"libdestrier_access.so", "libdestrier_access.dylib",
                                        "destrier_access.dll", NULL};
    void *library = graphics_open(names);
    if (library == NULL) {
        return;
    }
    *(void **)&graphics_reader.start = dlsym(library, "destrier_access_start");
    *(void **)&graphics_reader.update = dlsym(library, "destrier_access_update");
    *(void **)&graphics_reader.focus = dlsym(library, "destrier_access_focus");
    *(void **)&graphics_reader.take = dlsym(library, "destrier_access_take");
    if (graphics_reader.start == NULL || graphics_reader.update == NULL || graphics_reader.focus == NULL ||
        graphics_reader.take == NULL) {
        return;
    }
    graphics_reader.running = graphics_reader.start(native_window) != 0;
}

static void graphics_access_tell(const char *tree, size_t length) {
    const char *capture = getenv("DESTRIER_ACCESS_CAPTURE");
    if (capture != NULL && capture[0] != '\0') {
        FILE *file = fopen(capture, "w");
        if (file != NULL) {
            fwrite(tree, 1, length, file);
            fclose(file);
        }
    } else if (graphics_reader.running) {
        graphics_reader.update(tree, length);
    }
}

// Sends what screen readers asked for; whether anything was.
static bool graphics_access_answer(void) {
    bool any = false;
    const char *capture = getenv("DESTRIER_ACCESS_CAPTURE");
    if (capture != NULL && capture[0] != '\0' && graphics_reader.asked == NULL) {
        // A screen reader listens from the start, then asks.
        const char *ask = getenv("DESTRIER_ACCESS_ASK");
        size_t size = (ask != NULL ? strlen(ask) : 0) + 8;
        graphics_reader.asked = malloc(size);
        snprintf(graphics_reader.asked, size, "0 on%s%s", ask != NULL && ask[0] != '\0' ? ";" : "",
                 ask != NULL ? ask : "");
    }
    char line[4096];
    char event[4200];
    if (graphics_reader.asked != NULL && graphics_reader.asked[0] != '\0') {
        // One asked line (tests) at a time: the next waits for the tree
        // that this one changes.
        char *end = strchr(graphics_reader.asked, ';');
        size_t length = end != NULL ? (size_t)(end - graphics_reader.asked) : strlen(graphics_reader.asked);
        snprintf(event, sizeof event, "access\n%.*s", (int)length, graphics_reader.asked);
        memmove(graphics_reader.asked, graphics_reader.asked + length + (end != NULL ? 1 : 0),
                strlen(graphics_reader.asked + length + (end != NULL ? 1 : 0)) + 1);
        graphics_send(event);
        any = true;
    }
    while (graphics_reader.running) {
        size_t length = graphics_reader.take(line, sizeof line - 1);
        if (length == 0) {
            break;
        }
        snprintf(event, sizeof event, "access\n%.*s", (int)length, line);
        graphics_send(event);
        any = true;
    }
    return any;
}

// Milliseconds until the next timer is due (0 if one is), or -1 if none
// waits; while fetches run, a few milliseconds, to look for their answers.
static int32_t graphics_timer_wait(void) {
    double soonest = -1;
    for (size_t index = 0; index < graphics_after_count; index++) {
        if (soonest < 0 || graphics_afters[index].due < soonest) {
            soonest = graphics_afters[index].due;
        }
    }
    for (size_t index = 0; index < graphics_period_count; index++) {
        if (soonest < 0 || graphics_periods[index].due < soonest) {
            soonest = graphics_periods[index].due;
        }
    }
    // While a screen reader listens, its requests come from another
    // thread: they are looked for every 50 milliseconds.
    int32_t fetching = graphics_fetches_running() || graphics_media_playing() ? 10
                       : graphics_reader.running                                       ? 50
                                                                              : -1;
    if (soonest < 0) {
        return fetching;
    }
    double left = soonest - graphics_now();
    int32_t due = left <= 0 ? 0 : (int32_t)(left + 1);
    return fetching >= 0 && fetching < due ? fetching : due;
}

// The clipboard: the system's when a window is open, else one kept here
// (off screen, in tests).
static char *graphics_clipboard;

// Puts `text` on the clipboard: whether the system took it.
static bool graphics_copy(const char *text, size_t length) {
    char *copied = malloc(length + 1);
    memcpy(copied, text, length);
    copied[length] = '\0';
    if (sdl.SetClipboardText != NULL && sdl.problem == NULL && graphics_window_open) {
        bool taken = sdl.SetClipboardText(copied);
        free(copied);
        return taken;
    }
    free(graphics_clipboard);
    graphics_clipboard = copied;
    return true;
}

// What the clipboard holds, as text to free.
static char *graphics_pasted(void) {
    if (sdl.GetClipboardText != NULL && sdl.problem == NULL && graphics_window_open) {
        char *held = sdl.GetClipboardText();
        char *copied = strdup(held != NULL ? held : "");
        if (held != NULL) {
            sdl.free(held);
        }
        return copied;
    }
    return strdup(graphics_clipboard != NULL ? graphics_clipboard : "");
}

// Does the requests gathered so far, and sends the answers of `load`;
// those may make more requests, done in turn.
// ----- Phones: answers from other threads, safe areas, hiding, the back
// button, notifications ------------------------------------------------------------

// Wakes the loop, from any thread.
static void graphics_wake(void) {
    if (sdl.PushEvent != NULL) {
        SDLEvent wake;
        memset(&wake, 0, sizeof wake);
        wake.type = SDL_EVENT_USER_TYPE;
        sdl.PushEvent(&wake);
    }
}

// Hands `event` (allocated, freed once sent) to the loop from any thread,
// and wakes the loop.
static void graphics_answer_later(char *event) {
    pthread_mutex_lock(&graphics_fetch_lock);
    graphics_answers = realloc(graphics_answers, sizeof(char *) * (graphics_answer_count + 1));
    graphics_answers[graphics_answer_count++] = event;
    pthread_mutex_unlock(&graphics_fetch_lock);
    graphics_wake();
}

// The window's safe area as the end of a "start" or "resize" event: how
// far in from the top, right, bottom and left the system draws nothing
// over the app (a phone's status bar, notch, rounded corners, home
// indicator), in logical pixels; 0 on the desktop.
static void graphics_safe_text(SDLWindow *window, int width, int height, char *out,
                               size_t room) {
    int rect[4] = {0, 0, width, height};
    if (window == NULL || sdl.GetWindowSafeArea == NULL || !sdl.GetWindowSafeArea(window, rect) ||
        rect[2] <= 0 || rect[3] <= 0) {
        rect[0] = 0;
        rect[1] = 0;
        rect[2] = width;
        rect[3] = height;
    } else {
        double scale = graphics_window_scale(window);
        for (int index = 0; index < 4; index++) {
            rect[index] = (int)lround(rect[index] / scale);
        }
    }
    int top = rect[1], left = rect[0];
    int right = width - rect[0] - rect[2], bottom = height - rect[1] - rect[3];
    snprintf(out, room, "\n%d\n%d\n%d\n%d", top > 0 ? top : 0, right > 0 ? right : 0,
             bottom > 0 ? bottom : 0, left > 0 ? left : 0);
}

// Whether the app is hidden; how many times it was hidden (for the Android
// activity, which waits for it as it pauses).
static bool graphics_hidden = false;
static long long graphics_hidden_count = 0;
static pthread_mutex_t graphics_hide_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t graphics_hide_done = PTHREAD_COND_INITIALIZER;
// The thread of the window's loop.
static pthread_t graphics_loop_thread;

// Tells the app it is hidden (`on_hide`), its commands done (`save`
// written) when this returns.
static void graphics_hide(void) {
    graphics_hidden = true;
#ifdef DESTRIER_SOUND_PLAYER
    sound_pause(true);
#endif
    graphics_send("hidden");
    pthread_mutex_lock(&graphics_hide_lock);
    graphics_hidden_count++;
    pthread_cond_broadcast(&graphics_hide_done);
    pthread_mutex_unlock(&graphics_hide_lock);
}

#ifdef DESTRIER_IOS
// iOS apps reach UIKit and UserNotifications through the Objective-C
// runtime, as messages.
#include <objc/message.h>
#include <objc/runtime.h>

void *objc_autoreleasePoolPush(void);
void objc_autoreleasePoolPop(void *pool);

#define GRAPHICS_SEND(type) ((type)objc_msgSend)

static id graphics_ios_class(const char *name) {
    return (id)objc_getClass(name);
}

static id graphics_ios_text(const char *text, size_t length) {
    char *copied = malloc(length + 1);
    memcpy(copied, text, length);
    copied[length] = '\0';
    id made = GRAPHICS_SEND(id (*)(id, SEL, const char *))(
        graphics_ios_class("NSString"), sel_registerName("stringWithUTF8String:"), copied);
    free(copied);
    return made;
}

// A while more to run once the app goes away (`on_hide`'s save): iOS
// suspends an app soon after it leaves the screen.
static unsigned long graphics_ios_begin_task(void) {
    id application = GRAPHICS_SEND(id (*)(id, SEL))(graphics_ios_class("UIApplication"),
                                                    sel_registerName("sharedApplication"));
    if (application == NULL) {
        return 0;
    }
    return GRAPHICS_SEND(unsigned long (*)(id, SEL, void *))(
        application, sel_registerName("beginBackgroundTaskWithExpirationHandler:"), NULL);
}

static void graphics_ios_end_task(unsigned long task) {
    id application = GRAPHICS_SEND(id (*)(id, SEL))(graphics_ios_class("UIApplication"),
                                                    sel_registerName("sharedApplication"));
    if (application != NULL && task != 0) {
        GRAPHICS_SEND(void (*)(id, SEL, unsigned long))(
            application, sel_registerName("endBackgroundTask:"), task);
    }
}

static id graphics_ios_notifications(void) {
    id center = graphics_ios_class("UNUserNotificationCenter");
    return center == NULL ? NULL
                          : GRAPHICS_SEND(id (*)(id, SEL))(
                                center, sel_registerName("currentNotificationCenter"));
}
#endif

// Whether `event`, coming from SDL while the loop asks for events, hides
// a phone's app: it is told at once (in this watch), as the system may stop
// the app as soon as the event's callback returns.
static bool graphics_watch(void *data, SDLEvent *event) {
    (void)data;
    if ((event->type == SDL_EVENT_WILL_ENTER_BACKGROUND_TYPE ||
         event->type == SDL_EVENT_DID_ENTER_BACKGROUND_TYPE) &&
        graphics_phone && !graphics_hidden && graphics_sending == 0 &&
        pthread_equal(pthread_self(), graphics_loop_thread)) {
#ifdef DESTRIER_IOS
        unsigned long task = graphics_ios_begin_task();
        graphics_hide();
        graphics_ios_end_task(task);
#else
        graphics_hide();
#endif
    }
    return true;
}

#if defined(__ANDROID__) && defined(DESTRIER_ANDROID_APP)
// The app's Android activity (runtime/android/DestrierActivity.java): the
// back button, `on_hide` before it pauses, and notifications.
#include <jni.h>
#include <stdarg.h>

__attribute__((visibility("default"))) JNIEXPORT void JNICALL
Java_org_destrier_app_DestrierActivity_nativeBack(JNIEnv *env, jclass class) {
    (void)env;
    (void)class;
    graphics_answer_later(strdup("back"));
}

// The window has a surface, or is about to lose it: Android may only have
// it back once nothing draws on it, so this waits for the frame being drawn.
__attribute__((visibility("default"))) JNIEXPORT void JNICALL
Java_org_destrier_app_DestrierActivity_nativeSurface(JNIEnv *env, jclass class, jboolean there) {
    (void)env;
    (void)class;
    pthread_mutex_lock(&graphics_surface_lock);
    graphics_surface_there = there;
    if (there) {
        pthread_cond_broadcast(&graphics_surface_came);
    } else {
        graphics_surface_lost = true;
    }
    pthread_mutex_unlock(&graphics_surface_lock);
    if (there && graphics_window_open) {
        graphics_wake();
    }
}

// How many times the app was hidden, or -1 when there is no app to wait for
// (none open, or hidden already).
__attribute__((visibility("default"))) JNIEXPORT jlong JNICALL
Java_org_destrier_app_DestrierActivity_nativeHiddenTicket(JNIEnv *env, jclass class) {
    (void)env;
    (void)class;
    if (!graphics_window_open || graphics_hidden) {
        return -1;
    }
    pthread_mutex_lock(&graphics_hide_lock);
    long long count = graphics_hidden_count;
    pthread_mutex_unlock(&graphics_hide_lock);
    return (jlong)count;
}

// Waits until the app was hidden after `ticket`, for up to `milliseconds`.
__attribute__((visibility("default"))) JNIEXPORT void JNICALL
Java_org_destrier_app_DestrierActivity_nativeWaitHidden(JNIEnv *env, jclass class, jlong ticket,
                                                        jint milliseconds) {
    (void)env;
    (void)class;
    struct timespec until;
    clock_gettime(CLOCK_REALTIME, &until);
    until.tv_sec += milliseconds / 1000;
    until.tv_nsec += (long)(milliseconds % 1000) * 1000000L;
    if (until.tv_nsec >= 1000000000L) {
        until.tv_sec++;
        until.tv_nsec -= 1000000000L;
    }
    pthread_mutex_lock(&graphics_hide_lock);
    while (graphics_hidden_count <= ticket && graphics_window_open) {
        if (pthread_cond_timedwait(&graphics_hide_done, &graphics_hide_lock, &until) != 0) {
            break;
        }
    }
    pthread_mutex_unlock(&graphics_hide_lock);
}

__attribute__((visibility("default"))) JNIEXPORT void JNICALL
Java_org_destrier_app_DestrierActivity_nativeNotificationsAnswer(JNIEnv *env, jclass class,
                                                                 jint ticket, jboolean allowed) {
    (void)env;
    (void)class;
    char *event = malloc(64);
    snprintf(event, 64, "notifications\n%d\n%d", (int)ticket, allowed ? 1 : 0);
    graphics_answer_later(event);
}

// `text` as a Java string (from UTF-8, through UTF-16: JNI's own UTF-8 is
// not quite UTF-8).
static jstring graphics_java_text(JNIEnv *env, const char *text, size_t length) {
    jchar *units = malloc(sizeof(jchar) * (length + 1));
    size_t count = 0;
    for (size_t at = 0; at < length;) {
        unsigned char first = (unsigned char)text[at];
        uint32_t code = first;
        size_t size = first < 0x80 ? 1 : first < 0xE0 ? 2 : first < 0xF0 ? 3 : 4;
        if (at + size > length) {
            break;
        }
        if (size == 2) {
            code = ((uint32_t)(first & 0x1F) << 6) | (text[at + 1] & 0x3F);
        } else if (size == 3) {
            code = ((uint32_t)(first & 0x0F) << 12) | ((uint32_t)(text[at + 1] & 0x3F) << 6) |
                   (text[at + 2] & 0x3F);
        } else if (size == 4) {
            code = ((uint32_t)(first & 0x07) << 18) | ((uint32_t)(text[at + 1] & 0x3F) << 12) |
                   ((uint32_t)(text[at + 2] & 0x3F) << 6) | (text[at + 3] & 0x3F);
        }
        at += size;
        if (code >= 0x10000) {
            code -= 0x10000;
            units[count++] = (jchar)(0xD800 + (code >> 10));
            units[count++] = (jchar)(0xDC00 + (code & 0x3FF));
        } else {
            units[count++] = (jchar)code;
        }
    }
    jstring made = (*env)->NewString(env, units, (jsize)count);
    free(units);
    return made;
}

// Calls the activity's `method`; for a `Z` (boolean) method, gives its
// answer.
static bool graphics_android_call(const char *method, const char *signature, ...) {
    if (sdl.GetAndroidJNIEnv == NULL || sdl.GetAndroidActivity == NULL) {
        return false;
    }
    JNIEnv *env = sdl.GetAndroidJNIEnv();
    jobject activity = sdl.GetAndroidActivity();
    if (env == NULL || activity == NULL) {
        return false;
    }
    jclass class = (*env)->GetObjectClass(env, activity);
    jmethodID found = (*env)->GetMethodID(env, class, method, signature);
    bool answer = false;
    if (found != NULL) {
        va_list arguments;
        va_start(arguments, signature);
        if (signature[strlen(signature) - 1] == 'Z') {
            answer = (*env)->CallBooleanMethodV(env, activity, found, arguments);
        } else {
            (*env)->CallVoidMethodV(env, activity, found, arguments);
        }
        va_end(arguments);
    }
    if ((*env)->ExceptionCheck(env)) {
        (*env)->ExceptionDescribe(env);
        (*env)->ExceptionClear(env);
    }
    (*env)->DeleteLocalRef(env, class);
    (*env)->DeleteLocalRef(env, activity);
    return answer;
}
#endif

// ----- Desktop notifications (`notify_at`) -----------------------------------------
//
// On the desktop a notification is the system's own: a D-Bus
// `org.freedesktop.Notifications` call on Linux (libdbus, loaded when first
// needed), the notification area's balloon on Windows (shown as a toast on
// Windows 10 and later), and on macOS the UserNotifications framework in a
// bundled app (scheduled by the system: it shows when the app is closed
// too), `osascript`'s `display notification` for a program run outside an
// app bundle (`dst run`). Linux, Windows and a program outside a bundle keep
// the notifications asked for here, and show each when due, while the app
// runs. DESTRIER_NOTIFY_CAPTURE names a file that gets a line for each shown
// ("shown id<TAB>title<TAB>body") and closed ("closed id") instead (tests).

#if !defined(__ANDROID__) && !defined(DESTRIER_IOS) && !defined(DESTRIER_WEB)

typedef struct GraphicsNotice {
    char *id;
    long long at;  // nanoseconds since 1970
    char *title;
    char *body;
} GraphicsNotice;

// Asked for and not shown yet.
static GraphicsNotice *graphics_notices = NULL;
static size_t graphics_notice_count = 0;
// Shown: the id, and the system's number for it (to replace or close it).
typedef struct GraphicsShownNotice {
    char *id;
    uint32_t handle;
} GraphicsShownNotice;
static GraphicsShownNotice *graphics_shown_notices = NULL;
static size_t graphics_shown_notice_count = 0;
// The app's title, as the notifications' sender.
static char graphics_notice_app[256] = "Destrier";

static long long graphics_wall_now(void) {
    struct timespec now;
    clock_gettime(CLOCK_REALTIME, &now);
    return (long long)now.tv_sec * 1000000000LL + (long long)now.tv_nsec;
}

static const char *graphics_notice_capture(void) {
    const char *capture = getenv("DESTRIER_NOTIFY_CAPTURE");
    return capture != NULL && capture[0] != '\0' ? capture : NULL;
}

#if !defined(__APPLE__) && !defined(DESTRIER_WINDOWS)
// libdbus, by its stable C API (declared here: no headers needed).
static struct {
    bool tried;
    void *connection;
    void (*error_init)(void *error);
    void (*error_free)(void *error);
    void *(*bus_get)(int bus, void *error);
    void *(*message_new_method_call)(const char *destination, const char *path,
                                     const char *interface, const char *method);
    void (*message_iter_init_append)(void *message, void *iter);
    bool (*message_iter_append_basic)(void *iter, int type, const void *value);
    bool (*message_iter_open_container)(void *iter, int type, const char *signature, void *sub);
    bool (*message_iter_close_container)(void *iter, void *sub);
    void *(*connection_send_with_reply_and_block)(void *connection, void *message, int timeout,
                                                  void *error);
    bool (*message_get_args)(void *message, void *error, int first_type, ...);
    void (*message_unref)(void *message);
} graphics_dbus;

// The session bus, or NULL when there is none (no desktop session).
static void *graphics_dbus_connection(void) {
    if (graphics_dbus.tried) {
        return graphics_dbus.connection;
    }
    graphics_dbus.tried = true;
    void *library = dlopen("libdbus-1.so.3", RTLD_NOW | RTLD_LOCAL);
    if (library == NULL) {
        return NULL;
    }
#define GRAPHICS_DBUS(field, name)                                \
    *(void **)&graphics_dbus.field = dlsym(library, "dbus_" name); \
    if (graphics_dbus.field == NULL) {                            \
        return NULL;                                              \
    }
    GRAPHICS_DBUS(error_init, "error_init")
    GRAPHICS_DBUS(error_free, "error_free")
    GRAPHICS_DBUS(bus_get, "bus_get")
    GRAPHICS_DBUS(message_new_method_call, "message_new_method_call")
    GRAPHICS_DBUS(message_iter_init_append, "message_iter_init_append")
    GRAPHICS_DBUS(message_iter_append_basic, "message_iter_append_basic")
    GRAPHICS_DBUS(message_iter_open_container, "message_iter_open_container")
    GRAPHICS_DBUS(message_iter_close_container, "message_iter_close_container")
    GRAPHICS_DBUS(connection_send_with_reply_and_block, "connection_send_with_reply_and_block")
    GRAPHICS_DBUS(message_get_args, "message_get_args")
    GRAPHICS_DBUS(message_unref, "message_unref")
#undef GRAPHICS_DBUS
    // DBusError is four words; DBusMessageIter some fourteen.
    void *error[8] = {0};
    graphics_dbus.error_init(error);
    graphics_dbus.connection = graphics_dbus.bus_get(0, error);  // DBUS_BUS_SESSION
    graphics_dbus.error_free(error);
    return graphics_dbus.connection;
}

// Calls `method` of the notifications server, with `fill` adding the
// arguments; gives the reply (unref it) or NULL.
static void *graphics_dbus_call(const char *method, void (*fill)(void *iter, void *context),
                                void *context) {
    void *connection = graphics_dbus_connection();
    if (connection == NULL) {
        return NULL;
    }
    void *message = graphics_dbus.message_new_method_call(
        "org.freedesktop.Notifications", "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications", method);
    if (message == NULL) {
        return NULL;
    }
    if (fill != NULL) {
        void *iter[32] = {0};
        graphics_dbus.message_iter_init_append(message, iter);
        fill(iter, context);
    }
    void *error[8] = {0};
    graphics_dbus.error_init(error);
    void *reply =
        graphics_dbus.connection_send_with_reply_and_block(connection, message, 2000, error);
    graphics_dbus.error_free(error);
    graphics_dbus.message_unref(message);
    return reply;
}

typedef struct GraphicsDbusNotice {
    const char *title;
    const char *body;
    uint32_t replaces;
} GraphicsDbusNotice;

// Notify(app_name s, replaces_id u, app_icon s, summary s, body s,
// actions as, hints a{sv}, expire_timeout i).
static void graphics_dbus_notify_arguments(void *iter, void *context) {
    GraphicsDbusNotice *notice = context;
    const char *app = graphics_notice_app;
    const char *icon = "";
    int32_t timeout = -1;
    graphics_dbus.message_iter_append_basic(iter, 's', &app);
    graphics_dbus.message_iter_append_basic(iter, 'u', &notice->replaces);
    graphics_dbus.message_iter_append_basic(iter, 's', &icon);
    graphics_dbus.message_iter_append_basic(iter, 's', &notice->title);
    graphics_dbus.message_iter_append_basic(iter, 's', &notice->body);
    void *actions[32] = {0};
    graphics_dbus.message_iter_open_container(iter, 'a', "s", actions);
    graphics_dbus.message_iter_close_container(iter, actions);
    void *hints[32] = {0};
    graphics_dbus.message_iter_open_container(iter, 'a', "{sv}", hints);
    graphics_dbus.message_iter_close_container(iter, hints);
    graphics_dbus.message_iter_append_basic(iter, 'i', &timeout);
}

static void graphics_dbus_close_arguments(void *iter, void *context) {
    graphics_dbus.message_iter_append_basic(iter, 'u', context);
}
#endif

#ifdef __APPLE__
// macOS: the Objective-C runtime and UserNotifications, loaded when first
// needed (programs are not linked with them).
typedef void *GraphicsObject;
static struct {
    bool tried;
    bool bundled;  // in an app bundle: UserNotifications works
    GraphicsObject (*get_class)(const char *name);
    void *(*selector)(const char *name);
    void *send;  // objc_msgSend, cast per call
    GraphicsObject (*allocate_class)(GraphicsObject super, const char *name, size_t extra);
    bool (*add_method)(GraphicsObject cls, void *selector, void *implementation,
                       const char *types);
    void (*register_class)(GraphicsObject cls);
    void *global_block;  // _NSConcreteGlobalBlock
    GraphicsObject center;
} graphics_objc;

#define GRAPHICS_MSG(type) ((type)graphics_objc.send)

static GraphicsObject graphics_objc_text(const char *text) {
    return GRAPHICS_MSG(GraphicsObject (*)(GraphicsObject, void *, const char *))(
        graphics_objc.get_class("NSString"), graphics_objc.selector("stringWithUTF8String:"), text);
}

// A block as clang lays one out: a global block (it keeps nothing), so the
// runtime calls it as it is and copies it for nothing.
typedef struct GraphicsBlock {
    void *isa;
    int flags;
    int reserved;
    void *invoke;
    const struct GraphicsBlockDescriptor *descriptor;
} GraphicsBlock;

typedef struct GraphicsBlockDescriptor {
    unsigned long reserved;
    unsigned long size;
} GraphicsBlockDescriptor;

static const GraphicsBlockDescriptor graphics_block_descriptor = {0, sizeof(GraphicsBlock)};

static GraphicsBlock graphics_block(void *invoke) {
    // BLOCK_IS_GLOBAL.
    return (GraphicsBlock){graphics_objc.global_block, 1 << 28, 0, invoke,
                           &graphics_block_descriptor};
}

// The tickets of `notifications_allowed` and `ask_notifications` waiting
// for the system's answer, oldest first (they are answered in order).
static long long graphics_notice_tickets[64];
static size_t graphics_notice_ticket_count = 0;
static pthread_mutex_t graphics_notice_lock = PTHREAD_MUTEX_INITIALIZER;

static void graphics_notice_answer(bool allowed) {
    pthread_mutex_lock(&graphics_notice_lock);
    if (graphics_notice_ticket_count == 0) {
        pthread_mutex_unlock(&graphics_notice_lock);
        return;
    }
    long long ticket = graphics_notice_tickets[0];
    memmove(graphics_notice_tickets, graphics_notice_tickets + 1,
            sizeof(long long) * --graphics_notice_ticket_count);
    pthread_mutex_unlock(&graphics_notice_lock);
    char *event = malloc(64);
    snprintf(event, 64, "notifications\n%lld\n%d", ticket, allowed ? 1 : 0);
    graphics_answer_later(event);
}

static void graphics_notice_granted(GraphicsBlock *block, bool granted, GraphicsObject problem) {
    (void)block;
    (void)problem;
    graphics_notice_answer(granted);
}

static void graphics_notice_settings(GraphicsBlock *block, GraphicsObject settings) {
    (void)block;
    // Authorized, provisional or ephemeral.
    long status = GRAPHICS_MSG(long (*)(GraphicsObject, void *))(
        settings, graphics_objc.selector("authorizationStatus"));
    graphics_notice_answer(status >= 2 && status <= 4);
}

static GraphicsBlock graphics_granted_block;
static GraphicsBlock graphics_settings_block;

// The center's delegate shows notifications while the app is in front too
// (as a list entry, a banner and a sound); without it macOS keeps them
// quiet then.
static void graphics_notice_present(GraphicsObject self, void *selector, GraphicsObject center,
                                    GraphicsObject notification, GraphicsBlock *done) {
    (void)self;
    (void)selector;
    (void)center;
    (void)notification;
    ((void (*)(GraphicsBlock *, unsigned long))done->invoke)(done, 2 | 8 | 16);
}

static bool graphics_objc_load(void) {
    if (graphics_objc.tried) {
        return graphics_objc.center != NULL;
    }
    graphics_objc.tried = true;
    void *objc = dlopen("/usr/lib/libobjc.A.dylib", RTLD_NOW | RTLD_GLOBAL);
    void *foundation = dlopen("/System/Library/Frameworks/Foundation.framework/Foundation",
                              RTLD_NOW | RTLD_GLOBAL);
    void *notifications = dlopen(
        "/System/Library/Frameworks/UserNotifications.framework/UserNotifications",
        RTLD_NOW | RTLD_GLOBAL);
    if (objc == NULL || foundation == NULL) {
        return false;
    }
    *(void **)&graphics_objc.get_class = dlsym(objc, "objc_getClass");
    *(void **)&graphics_objc.selector = dlsym(objc, "sel_registerName");
    graphics_objc.send = dlsym(objc, "objc_msgSend");
    *(void **)&graphics_objc.allocate_class = dlsym(objc, "objc_allocateClassPair");
    *(void **)&graphics_objc.add_method = dlsym(objc, "class_addMethod");
    *(void **)&graphics_objc.register_class = dlsym(objc, "objc_registerClassPair");
    graphics_objc.global_block = dlsym(RTLD_DEFAULT, "_NSConcreteGlobalBlock");
    if (graphics_objc.get_class == NULL || graphics_objc.selector == NULL ||
        graphics_objc.send == NULL || graphics_objc.allocate_class == NULL ||
        graphics_objc.add_method == NULL || graphics_objc.register_class == NULL ||
        graphics_objc.global_block == NULL) {
        return false;
    }
    // Only an app bundle (with its identifier) may use UserNotifications:
    // elsewhere its center throws.
    GraphicsObject bundle = GRAPHICS_MSG(GraphicsObject (*)(GraphicsObject, void *))(
        graphics_objc.get_class("NSBundle"), graphics_objc.selector("mainBundle"));
    GraphicsObject identifier =
        bundle == NULL ? NULL
                       : GRAPHICS_MSG(GraphicsObject (*)(GraphicsObject, void *))(
                             bundle, graphics_objc.selector("bundleIdentifier"));
    GraphicsObject path =
        bundle == NULL ? NULL
                       : GRAPHICS_MSG(GraphicsObject (*)(GraphicsObject, void *))(
                             bundle, graphics_objc.selector("bundlePath"));
    bool app = path != NULL &&
               GRAPHICS_MSG(bool (*)(GraphicsObject, void *, GraphicsObject))(
                   path, graphics_objc.selector("hasSuffix:"), graphics_objc_text(".app"));
    GraphicsObject center_class = graphics_objc.get_class("UNUserNotificationCenter");
    if (notifications == NULL || identifier == NULL || !app || center_class == NULL) {
        return false;
    }
    graphics_objc.bundled = true;
    graphics_objc.center = GRAPHICS_MSG(GraphicsObject (*)(GraphicsObject, void *))(
        center_class, graphics_objc.selector("currentNotificationCenter"));
    graphics_granted_block = graphics_block((void *)graphics_notice_granted);
    graphics_settings_block = graphics_block((void *)graphics_notice_settings);
    GraphicsObject delegate_class = graphics_objc.allocate_class(
        graphics_objc.get_class("NSObject"), "DestrierNotificationDelegate", 0);
    if (delegate_class != NULL) {
        graphics_objc.add_method(
            delegate_class,
            graphics_objc.selector(
                "userNotificationCenter:willPresentNotification:withCompletionHandler:"),
            (void *)graphics_notice_present, "v@:@@@?");
        graphics_objc.register_class(delegate_class);
        GraphicsObject delegate = GRAPHICS_MSG(GraphicsObject (*)(GraphicsObject, void *))(
            delegate_class, graphics_objc.selector("new"));
        // Kept for good: the center holds its delegate weakly.
        GRAPHICS_MSG(void (*)(GraphicsObject, void *, GraphicsObject))(
            graphics_objc.center, graphics_objc.selector("setDelegate:"), delegate);
    }
    return graphics_objc.center != NULL;
}

static GraphicsObject graphics_objc_pool(void) {
    GraphicsObject pool = GRAPHICS_MSG(GraphicsObject (*)(GraphicsObject, void *))(
        graphics_objc.get_class("NSAutoreleasePool"), graphics_objc.selector("new"));
    return pool;
}

static void graphics_objc_drain(GraphicsObject pool) {
    GRAPHICS_MSG(void (*)(GraphicsObject, void *))(pool, graphics_objc.selector("drain"));
}

// A bundled app's notification, scheduled by the system.
static void graphics_bundled_notify(const char *id, long long at, const char *title,
                                    const char *body) {
    GraphicsObject pool = graphics_objc_pool();
    GraphicsObject content = GRAPHICS_MSG(GraphicsObject (*)(GraphicsObject, void *))(
        graphics_objc.get_class("UNMutableNotificationContent"), graphics_objc.selector("new"));
    GRAPHICS_MSG(void (*)(GraphicsObject, void *, GraphicsObject))(
        content, graphics_objc.selector("setTitle:"), graphics_objc_text(title));
    GRAPHICS_MSG(void (*)(GraphicsObject, void *, GraphicsObject))(
        content, graphics_objc.selector("setBody:"), graphics_objc_text(body));
    GRAPHICS_MSG(void (*)(GraphicsObject, void *, GraphicsObject))(
        content, graphics_objc.selector("setSound:"),
        GRAPHICS_MSG(GraphicsObject (*)(GraphicsObject, void *))(
            graphics_objc.get_class("UNNotificationSound"),
            graphics_objc.selector("defaultSound")));
    double seconds = (double)(at - graphics_wall_now()) / 1e9;
    // Due already: shown now (no trigger).
    GraphicsObject trigger =
        seconds < 1 ? NULL
                    : GRAPHICS_MSG(GraphicsObject (*)(GraphicsObject, void *, double, bool))(
                          graphics_objc.get_class("UNTimeIntervalNotificationTrigger"),
                          graphics_objc.selector("triggerWithTimeInterval:repeats:"), seconds,
                          false);
    GraphicsObject request =
        GRAPHICS_MSG(GraphicsObject (*)(GraphicsObject, void *, GraphicsObject, GraphicsObject,
                                        GraphicsObject))(
            graphics_objc.get_class("UNNotificationRequest"),
            graphics_objc.selector("requestWithIdentifier:content:trigger:"),
            graphics_objc_text(id), content, trigger);
    GRAPHICS_MSG(void (*)(GraphicsObject, void *, GraphicsObject, void *))(
        graphics_objc.center, graphics_objc.selector("addNotificationRequest:withCompletionHandler:"),
        request, NULL);
    GRAPHICS_MSG(void (*)(GraphicsObject, void *))(content, graphics_objc.selector("release"));
    graphics_objc_drain(pool);
}

static void graphics_bundled_unnotify(const char *id) {
    GraphicsObject pool = graphics_objc_pool();
    GraphicsObject ids = GRAPHICS_MSG(GraphicsObject (*)(GraphicsObject, void *, GraphicsObject))(
        graphics_objc.get_class("NSArray"), graphics_objc.selector("arrayWithObject:"),
        graphics_objc_text(id));
    GRAPHICS_MSG(void (*)(GraphicsObject, void *, GraphicsObject))(
        graphics_objc.center,
        graphics_objc.selector("removePendingNotificationRequestsWithIdentifiers:"), ids);
    GRAPHICS_MSG(void (*)(GraphicsObject, void *, GraphicsObject))(
        graphics_objc.center,
        graphics_objc.selector("removeDeliveredNotificationsWithIdentifiers:"), ids);
    graphics_objc_drain(pool);
}

// AppleScript's quoted text: `"` and `\` escaped.
static char *graphics_applescript_text(const char *text) {
    size_t length = strlen(text);
    char *quoted = malloc(length * 2 + 3);
    size_t at = 0;
    quoted[at++] = '"';
    for (size_t index = 0; index < length; index++) {
        if (text[index] == '"' || text[index] == '\\') {
            quoted[at++] = '\\';
        }
        quoted[at++] = text[index];
    }
    quoted[at++] = '"';
    quoted[at] = '\0';
    return quoted;
}
#endif

#ifdef DESTRIER_WINDOWS
static wchar_t *graphics_wide(const char *text) {
    int count = MultiByteToWideChar(CP_UTF8, 0, text, -1, NULL, 0);
    wchar_t *wide = malloc(sizeof(wchar_t) * (size_t)(count > 0 ? count : 1));
    if (count <= 0 || MultiByteToWideChar(CP_UTF8, 0, text, -1, wide, count) <= 0) {
        wide[0] = 0;
    }
    return wide;
}

// The app's icon in the notification area, added with the first
// notification (its balloon is the notification) and taken away as the app
// ends.
static bool graphics_tray_added = false;

static void graphics_tray_icon(NOTIFYICONDATAW *data) {
    memset(data, 0, sizeof *data);
    data->cbSize = sizeof *data;
    data->hWnd = graphics_window != NULL
                     ? (HWND)sdl.GetPointerProperty(sdl.GetWindowProperties(graphics_window),
                                                    "SDL.window.win32.hwnd", NULL)
                     : NULL;
    data->uID = 1;
}

static void graphics_tray_remove(void) {
    if (graphics_tray_added) {
        NOTIFYICONDATAW data;
        graphics_tray_icon(&data);
        Shell_NotifyIconW(NIM_DELETE, &data);
        graphics_tray_added = false;
    }
}
#endif

// Shows a notification now; gives the system's number for it (0 when it
// has none, or when it could not be shown).
static uint32_t graphics_notice_show(const char *id, const char *title, const char *body,
                                     uint32_t replaces) {
    const char *capture = graphics_notice_capture();
    if (capture != NULL) {
        FILE *file = fopen(capture, "a");
        if (file != NULL) {
            fprintf(file, "shown %s\t%s\t%s\n", id, title, body);
            fclose(file);
        }
        return 1;
    }
#if defined(__APPLE__)
    (void)replaces;
    (void)id;
    char *quoted_body = graphics_applescript_text(body);
    char *quoted_title = graphics_applescript_text(title);
    char *script = malloc(strlen(quoted_body) + strlen(quoted_title) + 64);
    sprintf(script, "display notification %s with title %s", quoted_body, quoted_title);
    char *arguments[] = {"osascript", "-e", script, NULL};
    extern char **environ;
    pid_t child;
    if (posix_spawnp(&child, arguments[0], NULL, NULL, arguments, environ) == 0) {
        pthread_t reaper;
        pid_t *kept = malloc(sizeof(pid_t));
        *kept = child;
        if (pthread_create(&reaper, NULL, graphics_reap, kept) == 0) {
            pthread_detach(reaper);
        } else {
            free(kept);
        }
    }
    free(script);
    free(quoted_title);
    free(quoted_body);
    return 0;
#elif defined(DESTRIER_WINDOWS)
    (void)id;
    (void)replaces;
    NOTIFYICONDATAW data;
    graphics_tray_icon(&data);
    if (data.hWnd == NULL) {
        return 0;
    }
    if (!graphics_tray_added) {
        data.uFlags = NIF_ICON | NIF_TIP;
        // The program's icon (resource 1, from `dst bundle`), else the
        // system's for applications (IDI_APPLICATION, 32512). (user32's
        // LoadIconW: windows.h leaves it out here, NOUSER.)
        HICON(WINAPI * load_icon)(HINSTANCE, LPCWSTR) = (HICON(WINAPI *)(HINSTANCE, LPCWSTR))(
            void *)GetProcAddress(LoadLibraryA("user32.dll"), "LoadIconW");
        if (load_icon != NULL) {
            data.hIcon = load_icon(GetModuleHandleW(NULL), (LPCWSTR)(uintptr_t)1);
            if (data.hIcon == NULL) {
                data.hIcon = load_icon(NULL, (LPCWSTR)(uintptr_t)32512);
            }
        }
        wchar_t *tip = graphics_wide(graphics_notice_app);
        wcsncpy(data.szTip, tip, sizeof data.szTip / sizeof(wchar_t) - 1);
        free(tip);
        graphics_tray_added = Shell_NotifyIconW(NIM_ADD, &data) != FALSE;
        data.uFlags = 0;
    }
    data.uFlags = NIF_INFO;
    wchar_t *wide_title = graphics_wide(title);
    wchar_t *wide_body = graphics_wide(body);
    wcsncpy(data.szInfoTitle, wide_title, sizeof data.szInfoTitle / sizeof(wchar_t) - 1);
    wcsncpy(data.szInfo, wide_body[0] != 0 ? wide_body : L" ",
            sizeof data.szInfo / sizeof(wchar_t) - 1);
    data.dwInfoFlags = NIIF_INFO;
    Shell_NotifyIconW(NIM_MODIFY, &data);
    free(wide_title);
    free(wide_body);
    return 1;
#else
    (void)id;
    GraphicsDbusNotice notice = {title, body, replaces};
    void *reply = graphics_dbus_call("Notify", graphics_dbus_notify_arguments, &notice);
    if (reply == NULL) {
        return 0;
    }
    uint32_t handle = 0;
    void *error[8] = {0};
    graphics_dbus.error_init(error);
    if (!graphics_dbus.message_get_args(reply, error, 'u', &handle, 0)) {
        handle = 0;
    }
    graphics_dbus.error_free(error);
    graphics_dbus.message_unref(reply);
    return handle;
#endif
}

// Takes a shown notification away.
static void graphics_notice_close(const char *id, uint32_t handle) {
    const char *capture = graphics_notice_capture();
    if (capture != NULL) {
        FILE *file = fopen(capture, "a");
        if (file != NULL) {
            fprintf(file, "closed %s\n", id);
            fclose(file);
        }
        return;
    }
#if defined(__APPLE__)
    // `osascript`'s notifications cannot be taken back.
    (void)handle;
#elif defined(DESTRIER_WINDOWS)
    (void)handle;
    // An empty balloon takes the shown one away.
    NOTIFYICONDATAW data;
    graphics_tray_icon(&data);
    if (graphics_tray_added) {
        data.uFlags = NIF_INFO;
        Shell_NotifyIconW(NIM_MODIFY, &data);
    }
#else
    if (handle != 0) {
        void *reply = graphics_dbus_call("CloseNotification", graphics_dbus_close_arguments, &handle);
        if (reply != NULL) {
            graphics_dbus.message_unref(reply);
        }
    }
#endif
}

// Forgets what is asked or shown under `id`: gives the system's number of
// the one shown (0 when none is).
static uint32_t graphics_notice_forget(const char *id, bool close) {
    for (size_t index = 0; index < graphics_notice_count; index++) {
        if (strcmp(graphics_notices[index].id, id) == 0) {
            free(graphics_notices[index].id);
            free(graphics_notices[index].title);
            free(graphics_notices[index].body);
            graphics_notices[index] = graphics_notices[--graphics_notice_count];
            break;
        }
    }
    uint32_t handle = 0;
    for (size_t index = 0; index < graphics_shown_notice_count; index++) {
        if (strcmp(graphics_shown_notices[index].id, id) == 0) {
            handle = graphics_shown_notices[index].handle;
            if (close) {
                graphics_notice_close(id, handle);
            }
            free(graphics_shown_notices[index].id);
            graphics_shown_notices[index] = graphics_shown_notices[--graphics_shown_notice_count];
            break;
        }
    }
    return handle;
}

// Shows the notifications due by now; gives whether any was.
static bool graphics_fire_notices(void) {
    bool fired = false;
    long long now = graphics_wall_now();
    for (size_t index = 0; index < graphics_notice_count;) {
        GraphicsNotice notice = graphics_notices[index];
        if (notice.at > now) {
            index++;
            continue;
        }
        graphics_notices[index] = graphics_notices[--graphics_notice_count];
        // Shown again under its id: it replaces the one shown.
        uint32_t replaces = 0;
        for (size_t shown = 0; shown < graphics_shown_notice_count; shown++) {
            if (strcmp(graphics_shown_notices[shown].id, notice.id) == 0) {
                replaces = graphics_shown_notices[shown].handle;
                free(graphics_shown_notices[shown].id);
                graphics_shown_notices[shown] = graphics_shown_notices[--graphics_shown_notice_count];
                break;
            }
        }
        uint32_t handle = graphics_notice_show(notice.id, notice.title, notice.body, replaces);
        graphics_shown_notices = realloc(graphics_shown_notices, sizeof(GraphicsShownNotice) *
                                                                     (graphics_shown_notice_count + 1));
        graphics_shown_notices[graphics_shown_notice_count++] = (GraphicsShownNotice){notice.id, handle};
        free(notice.title);
        free(notice.body);
        fired = true;
    }
    return fired;
}

// Milliseconds until the next notification is due (at most a minute: the
// clock may change meanwhile), or -1 when none waits.
static int32_t graphics_notice_wait(void) {
    if (graphics_notice_count == 0) {
        return -1;
    }
    long long soonest = graphics_notices[0].at;
    for (size_t index = 1; index < graphics_notice_count; index++) {
        if (graphics_notices[index].at < soonest) {
            soonest = graphics_notices[index].at;
        }
    }
    long long left = (soonest - graphics_wall_now()) / 1000000LL + 1;
    return left <= 0 ? 0 : left > 60000 ? 60000 : (int32_t)left;
}

static void graphics_desktop_notify(const char *id, long long at, const char *title,
                                    const char *body) {
#ifdef __APPLE__
    if (graphics_notice_capture() == NULL && graphics_objc_load()) {
        graphics_bundled_notify(id, at, title, body);
        return;
    }
#endif
    // A new one replaces what was asked under its id (and, when due, what
    // shows under it).
    for (size_t index = 0; index < graphics_notice_count; index++) {
        if (strcmp(graphics_notices[index].id, id) == 0) {
            free(graphics_notices[index].id);
            free(graphics_notices[index].title);
            free(graphics_notices[index].body);
            graphics_notices[index] = graphics_notices[--graphics_notice_count];
            break;
        }
    }
    graphics_notices = realloc(graphics_notices, sizeof(GraphicsNotice) * (graphics_notice_count + 1));
    graphics_notices[graphics_notice_count++] =
        (GraphicsNotice){strdup(id), at, strdup(title), strdup(body)};
}

static void graphics_desktop_unnotify(const char *id) {
#ifdef __APPLE__
    if (graphics_notice_capture() == NULL && graphics_objc_load()) {
        graphics_bundled_unnotify(id);
        return;
    }
#endif
    graphics_notice_forget(id, true);
}

// Whether notifications may show: on Linux, when a notifications server
// answers; on Windows always; on macOS, what the person allowed (a bundled
// app), always for a program outside a bundle. Gives -1 when the answer
// comes later (graphics_answer_later).
static int graphics_desktop_allowed(long long number, bool ask) {
    if (graphics_notice_capture() != NULL) {
        return 1;
    }
#if defined(__APPLE__)
    if (!graphics_objc_load()) {
        return 1;
    }
    pthread_mutex_lock(&graphics_notice_lock);
    if (graphics_notice_ticket_count == sizeof graphics_notice_tickets / sizeof(long long)) {
        pthread_mutex_unlock(&graphics_notice_lock);
        return 0;
    }
    graphics_notice_tickets[graphics_notice_ticket_count++] = number;
    pthread_mutex_unlock(&graphics_notice_lock);
    if (ask) {
        // Alerts, sounds and badges.
        GRAPHICS_MSG(void (*)(GraphicsObject, void *, unsigned long, void *))(
            graphics_objc.center,
            graphics_objc.selector("requestAuthorizationWithOptions:completionHandler:"), 7,
            &graphics_granted_block);
    } else {
        GRAPHICS_MSG(void (*)(GraphicsObject, void *, void *))(
            graphics_objc.center,
            graphics_objc.selector("getNotificationSettingsWithCompletionHandler:"),
            &graphics_settings_block);
    }
    return -1;
#elif defined(DESTRIER_WINDOWS)
    (void)number;
    (void)ask;
    return 1;
#else
    (void)number;
    (void)ask;
    void *reply = graphics_dbus_call("GetServerInformation", NULL, NULL);
    if (reply == NULL) {
        return 0;
    }
    graphics_dbus.message_unref(reply);
    return 1;
#endif
}

#elif !defined(DESTRIER_WEB)
// On phones the system schedules notifications (below).
static char graphics_notice_app[256];
static bool graphics_fire_notices(void) {
    return false;
}
static int32_t graphics_notice_wait(void) {
    return -1;
}
// (An Android program that is not an app has no notifications.)
#if defined(__ANDROID__) && !defined(DESTRIER_ANDROID_APP)
static void graphics_desktop_notify(const char *id, long long at, const char *title,
                                    const char *body) {
    (void)id;
    (void)at;
    (void)title;
    (void)body;
}
static void graphics_desktop_unnotify(const char *id) {
    (void)id;
}
static int graphics_desktop_allowed(long long number, bool ask) {
    (void)number;
    (void)ask;
    return 0;
}
#endif
#endif

// `notify_at`: shows `title` and `body` at `at` (nanoseconds since 1970),
// replacing what was asked before under `id`.
static void graphics_notify(const char *named_id, size_t id_length, long long at, const char *title,
                            size_t title_length, const char *body, size_t body_length) {
#if defined(__ANDROID__) && defined(DESTRIER_ANDROID_APP)
    JNIEnv *env = sdl.GetAndroidJNIEnv != NULL ? sdl.GetAndroidJNIEnv() : NULL;
    if (env == NULL) {
        return;
    }
    jstring java_id = graphics_java_text(env, named_id, id_length);
    jstring titled = graphics_java_text(env, title, title_length);
    jstring said = graphics_java_text(env, body, body_length);
    graphics_android_call("scheduleNotification",
                          "(Ljava/lang/String;JLjava/lang/String;Ljava/lang/String;)V", java_id,
                          (jlong)(at / 1000000LL), titled, said);
    (*env)->DeleteLocalRef(env, java_id);
    (*env)->DeleteLocalRef(env, titled);
    (*env)->DeleteLocalRef(env, said);
#elif defined(DESTRIER_IOS)
    id center = graphics_ios_notifications();
    if (center == NULL) {
        return;
    }
    void *pool = objc_autoreleasePoolPush();
    id content = GRAPHICS_SEND(id (*)(id, SEL))(graphics_ios_class("UNMutableNotificationContent"),
                                                sel_registerName("new"));
    GRAPHICS_SEND(void (*)(id, SEL, id))(content, sel_registerName("setTitle:"),
                                         graphics_ios_text(title, title_length));
    GRAPHICS_SEND(void (*)(id, SEL, id))(content, sel_registerName("setBody:"),
                                         graphics_ios_text(body, body_length));
    GRAPHICS_SEND(void (*)(id, SEL, id))(
        content, sel_registerName("setSound:"),
        GRAPHICS_SEND(id (*)(id, SEL))(graphics_ios_class("UNNotificationSound"),
                                       sel_registerName("defaultSound")));
    struct timespec now;
    clock_gettime(CLOCK_REALTIME, &now);
    double seconds =
        (double)(at - ((long long)now.tv_sec * 1000000000LL + now.tv_nsec)) / 1e9;
    id trigger = GRAPHICS_SEND(id (*)(id, SEL, double, bool))(
        graphics_ios_class("UNTimeIntervalNotificationTrigger"),
        sel_registerName("triggerWithTimeInterval:repeats:"), seconds < 1 ? 1 : seconds, false);
    id request = GRAPHICS_SEND(id (*)(id, SEL, id, id, id))(
        graphics_ios_class("UNNotificationRequest"),
        sel_registerName("requestWithIdentifier:content:trigger:"),
        graphics_ios_text(named_id, id_length), content, trigger);
    GRAPHICS_SEND(void (*)(id, SEL, id, void *))(
        center, sel_registerName("addNotificationRequest:withCompletionHandler:"), request, NULL);
    GRAPHICS_SEND(void (*)(id, SEL))(content, sel_registerName("release"));
    objc_autoreleasePoolPop(pool);
#else
    char *id = strndup(named_id, id_length);
    char *titled = strndup(title, title_length);
    char *said = strndup(body, body_length);
    graphics_desktop_notify(id, at, titled, said);
    free(id);
    free(titled);
    free(said);
#endif
}

// `cancel_notification`: forgets what `notify_at` asked under `id`, and
// takes it away if it shows.
static void graphics_unnotify(const char *named_id, size_t id_length) {
#if defined(__ANDROID__) && defined(DESTRIER_ANDROID_APP)
    JNIEnv *env = sdl.GetAndroidJNIEnv != NULL ? sdl.GetAndroidJNIEnv() : NULL;
    if (env == NULL) {
        return;
    }
    jstring java_id = graphics_java_text(env, named_id, id_length);
    graphics_android_call("cancelNotification", "(Ljava/lang/String;)V", java_id);
    (*env)->DeleteLocalRef(env, java_id);
#elif defined(DESTRIER_IOS)
    id center = graphics_ios_notifications();
    if (center == NULL) {
        return;
    }
    void *pool = objc_autoreleasePoolPush();
    id ids = GRAPHICS_SEND(id (*)(id, SEL, id))(graphics_ios_class("NSArray"),
                                                sel_registerName("arrayWithObject:"),
                                                graphics_ios_text(named_id, id_length));
    GRAPHICS_SEND(void (*)(id, SEL, id))(
        center, sel_registerName("removePendingNotificationRequestsWithIdentifiers:"), ids);
    GRAPHICS_SEND(void (*)(id, SEL, id))(
        center, sel_registerName("removeDeliveredNotificationsWithIdentifiers:"), ids);
    objc_autoreleasePoolPop(pool);
#else
    char *id = strndup(named_id, id_length);
    graphics_desktop_unnotify(id);
    free(id);
#endif
}

// `notifications_allowed` and `ask_notifications` (`ask`): answers
// `number` with whether notifications may show (see
// graphics_desktop_allowed for the desktop).
static void graphics_notifications(long long number, bool ask) {
#if defined(__ANDROID__) && defined(DESTRIER_ANDROID_APP)
    if (ask) {
        graphics_android_call("askNotifications", "(I)V", (jint)number);
        return;
    }
    bool allowed = graphics_android_call("notificationsAllowed", "()Z");
#elif defined(DESTRIER_IOS)
    id center = graphics_ios_notifications();
    if (center != NULL) {
        long long ticket = number;
        if (ask) {
            void (^asked)(bool, id) = ^(bool granted, id problem) {
                (void)problem;
                char *event = malloc(64);
                snprintf(event, 64, "notifications\n%lld\n%d", ticket, granted ? 1 : 0);
                graphics_answer_later(event);
            };
            // Alerts, sounds and badges.
            GRAPHICS_SEND(void (*)(id, SEL, unsigned long, void *))(
                center, sel_registerName("requestAuthorizationWithOptions:completionHandler:"), 7,
                (void *)asked);
        } else {
            void (^read)(id) = ^(id settings) {
                // Authorized, provisional or ephemeral.
                long status = GRAPHICS_SEND(long (*)(id, SEL))(
                    settings, sel_registerName("authorizationStatus"));
                char *event = malloc(64);
                snprintf(event, 64, "notifications\n%lld\n%d", ticket,
                         status >= 2 && status <= 4 ? 1 : 0);
                graphics_answer_later(event);
            };
            GRAPHICS_SEND(void (*)(id, SEL, void *))(
                center, sel_registerName("getNotificationSettingsWithCompletionHandler:"),
                (void *)read);
        }
        return;
    }
    bool allowed = false;
#else
    int answer = graphics_desktop_allowed(number, ask);
    if (answer < 0) {
        return;
    }
    bool allowed = answer == 1;
#endif
    char event[64];
    snprintf(event, sizeof event, "notifications\n%lld\n%d", number, allowed ? 1 : 0);
    graphics_send(event);
}

// ----- The phone's features: haptics, the share sheet, secrets ----------------------

// DESTRIER_PHONE_CAPTURE names a file that gets, a line each, what the app
// asked of the phone (`haptic light`, `share <title> <text> <files>`),
// instead of the phone doing it (tests).
static bool graphics_phone_captured(const char *line) {
    const char *capture = getenv("DESTRIER_PHONE_CAPTURE");
    if (capture == NULL || capture[0] == '\0') {
        return false;
    }
    FILE *file = fopen(capture, "a");
    if (file != NULL) {
        fprintf(file, "%s\n", line);
        fclose(file);
    }
    return true;
}

#if defined(__ANDROID__) && defined(DESTRIER_ANDROID_APP)
// A Java string's text as UTF-8, to free.
static char *graphics_java_utf8(JNIEnv *env, jstring text) {
    jsize count = (*env)->GetStringLength(env, text);
    const jchar *units = (*env)->GetStringChars(env, text, NULL);
    char *out = malloc((size_t)count * 3 + 1);
    size_t length = 0;
    for (jsize at = 0; at < count; at++) {
        uint32_t code = units[at];
        if (code >= 0xD800 && code < 0xDC00 && at + 1 < count && units[at + 1] >= 0xDC00 &&
            units[at + 1] < 0xE000) {
            code = 0x10000 + ((code - 0xD800) << 10) + (units[at + 1] - 0xDC00);
            at++;
        }
        if (code < 0x80) {
            out[length++] = (char)code;
        } else if (code < 0x800) {
            out[length++] = (char)(0xC0 | (code >> 6));
            out[length++] = (char)(0x80 | (code & 0x3F));
        } else if (code < 0x10000) {
            out[length++] = (char)(0xE0 | (code >> 12));
            out[length++] = (char)(0x80 | ((code >> 6) & 0x3F));
            out[length++] = (char)(0x80 | (code & 0x3F));
        } else {
            out[length++] = (char)(0xF0 | (code >> 18));
            out[length++] = (char)(0x80 | ((code >> 12) & 0x3F));
            out[length++] = (char)(0x80 | ((code >> 6) & 0x3F));
            out[length++] = (char)(0x80 | (code & 0x3F));
        }
    }
    out[length] = '\0';
    (*env)->ReleaseStringChars(env, text, units);
    return out;
}

// Calls the activity's `method`, which takes a string and gives one: its
// answer as UTF-8 to free, or NULL.
static char *graphics_android_text(const char *method, const char *given, size_t length) {
    if (sdl.GetAndroidJNIEnv == NULL || sdl.GetAndroidActivity == NULL) {
        return NULL;
    }
    JNIEnv *env = sdl.GetAndroidJNIEnv();
    jobject activity = sdl.GetAndroidActivity();
    if (env == NULL || activity == NULL) {
        return NULL;
    }
    jclass class = (*env)->GetObjectClass(env, activity);
    jmethodID found =
        (*env)->GetMethodID(env, class, method, "(Ljava/lang/String;)Ljava/lang/String;");
    char *answer = NULL;
    if (found != NULL) {
        jstring argument = graphics_java_text(env, given, length);
        jstring text = (*env)->CallObjectMethod(env, activity, found, argument);
        if (!(*env)->ExceptionCheck(env) && text != NULL) {
            answer = graphics_java_utf8(env, text);
            (*env)->DeleteLocalRef(env, text);
        }
        (*env)->DeleteLocalRef(env, argument);
    }
    if ((*env)->ExceptionCheck(env)) {
        (*env)->ExceptionDescribe(env);
        (*env)->ExceptionClear(env);
    }
    (*env)->DeleteLocalRef(env, class);
    (*env)->DeleteLocalRef(env, activity);
    return answer;
}
#endif

#ifdef DESTRIER_IOS
#include <CoreFoundation/CoreFoundation.h>
#include <CoreGraphics/CGGeometry.h>
#include <Security/Security.h>

// The view controller at the top of the window, to present a sheet from.
static id graphics_ios_presenter(void) {
    if (graphics_window == NULL) {
        return NULL;
    }
    id window = sdl.GetPointerProperty(sdl.GetWindowProperties(graphics_window),
                                       "SDL.window.uikit.window", NULL);
    id controller = window != NULL ? GRAPHICS_SEND(id (*)(id, SEL))(
                                         window, sel_registerName("rootViewController"))
                                   : NULL;
    while (controller != NULL) {
        id above =
            GRAPHICS_SEND(id (*)(id, SEL))(controller, sel_registerName("presentedViewController"));
        if (above == NULL) {
            break;
        }
        controller = above;
    }
    return controller;
}

// The Keychain's query for the secret `key` of this app.
static CFMutableDictionaryRef graphics_ios_secret_query(const char *key, size_t length) {
    CFMutableDictionaryRef query = CFDictionaryCreateMutable(
        NULL, 0, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
    CFStringRef account =
        CFStringCreateWithBytes(NULL, (const UInt8 *)key, (CFIndex)length, kCFStringEncodingUTF8, false);
    CFDictionarySetValue(query, kSecClass, kSecClassGenericPassword);
    CFDictionarySetValue(query, kSecAttrService, CFSTR("destrier.secrets"));
    CFDictionarySetValue(query, kSecAttrAccount, account != NULL ? account : CFSTR(""));
    if (account != NULL) {
        CFRelease(account);
    }
    return query;
}
#endif

// `haptic`: the phone's haptic engine gives `feel` ("light", "success"...).
static void graphics_haptic(const char *feel, size_t length) {
    char named[32];
    snprintf(named, sizeof named, "%.*s", (int)(length < 31 ? length : 31), feel);
    char line[64];
    snprintf(line, sizeof line, "haptic %s", named);
    if (graphics_phone_captured(line)) {
        return;
    }
#if defined(__ANDROID__) && defined(DESTRIER_ANDROID_APP)
    JNIEnv *env = sdl.GetAndroidJNIEnv != NULL ? sdl.GetAndroidJNIEnv() : NULL;
    if (env == NULL) {
        return;
    }
    jstring java_feel = graphics_java_text(env, named, strlen(named));
    graphics_android_call("haptic", "(Ljava/lang/String;)V", java_feel);
    (*env)->DeleteLocalRef(env, java_feel);
#elif defined(DESTRIER_IOS)
    void *pool = objc_autoreleasePoolPush();
    id generator = NULL;
    if (strcmp(named, "selection") == 0) {
        generator = GRAPHICS_SEND(id (*)(id, SEL))(graphics_ios_class("UISelectionFeedbackGenerator"),
                                                   sel_registerName("new"));
        GRAPHICS_SEND(void (*)(id, SEL))(generator, sel_registerName("selectionChanged"));
    } else if (strcmp(named, "success") == 0 || strcmp(named, "warning") == 0 ||
               strcmp(named, "failure") == 0) {
        // UINotificationFeedbackType: success, warning, error.
        long type = named[0] == 's' ? 0 : named[0] == 'w' ? 1 : 2;
        generator = GRAPHICS_SEND(id (*)(id, SEL))(
            graphics_ios_class("UINotificationFeedbackGenerator"), sel_registerName("new"));
        GRAPHICS_SEND(void (*)(id, SEL, long))(generator, sel_registerName("notificationOccurred:"),
                                               type);
    } else {
        // UIImpactFeedbackStyle: light, medium, heavy.
        long style = strcmp(named, "heavy") == 0 ? 2 : strcmp(named, "medium") == 0 ? 1 : 0;
        generator = GRAPHICS_SEND(id (*)(id, SEL))(graphics_ios_class("UIImpactFeedbackGenerator"),
                                                   sel_registerName("alloc"));
        generator = GRAPHICS_SEND(id (*)(id, SEL, long))(generator,
                                                         sel_registerName("initWithStyle:"), style);
        GRAPHICS_SEND(void (*)(id, SEL))(generator, sel_registerName("impactOccurred"));
    }
    if (generator != NULL) {
        GRAPHICS_SEND(void (*)(id, SEL))(generator, sel_registerName("release"));
    }
    objc_autoreleasePoolPop(pool);
#endif
}

// The files of the next `share` ("share_file" requests): names, kinds and
// bytes.
typedef struct {
    char *name;
    char *kind;
    String *bytes;
} GraphicsSharedFile;

static GraphicsSharedFile *graphics_shared_files = NULL;
static size_t graphics_shared_count = 0;

// A "share_file" request: "name\nkind", and the bytes in base64.
static void graphics_share_file(const char *key, size_t key_length, const char *value,
                                size_t value_length) {
    const char *line = memchr(key, '\n', key_length);
    String *encoded = destrier_string_new(value, (int64_t)value_length);
    String *bytes = destrier_bytes_from_base64(encoded);
    destrier_release(encoded);
    if (line == NULL || bytes == NULL) {
        if (bytes != NULL) {
            destrier_release(bytes);
        }
        return;
    }
    // Only the file's own name: never a folder.
    char *name = strndup(key, (size_t)(line - key));
    for (char *at = name; *at != '\0'; at++) {
        if (*at == '/' || *at == '\\') {
            *at = '_';
        }
    }
    if (name[0] == '\0' || strcmp(name, ".") == 0 || strcmp(name, "..") == 0) {
        free(name);
        name = strdup("file");
    }
    graphics_shared_files = realloc(graphics_shared_files,
                                    sizeof(GraphicsSharedFile) * (graphics_shared_count + 1));
    graphics_shared_files[graphics_shared_count++] = (GraphicsSharedFile){
        name, strndup(line + 1, (size_t)(key + key_length - line - 1)), bytes};
}

static void graphics_shared_forget(void) {
    for (size_t index = 0; index < graphics_shared_count; index++) {
        free(graphics_shared_files[index].name);
        free(graphics_shared_files[index].kind);
        destrier_release(graphics_shared_files[index].bytes);
    }
    free(graphics_shared_files);
    graphics_shared_files = NULL;
    graphics_shared_count = 0;
}

#ifdef DESTRIER_IOS
// Writes the shared files into the app's temporary folder, under a folder
// of their own: their URLs, to release (NULL when one cannot be written).
static id graphics_ios_shared_urls(void) {
    const char *temporary = getenv("TMPDIR");
    char folder[PATH_MAX];
    snprintf(folder, sizeof folder, "%s/destrier-shared", temporary != NULL ? temporary : "/tmp");
    mkdir(folder, 0700);
    id urls = GRAPHICS_SEND(id (*)(id, SEL))(graphics_ios_class("NSMutableArray"),
                                              sel_registerName("new"));
    for (size_t index = 0; index < graphics_shared_count; index++) {
        GraphicsSharedFile *file = &graphics_shared_files[index];
        char path[PATH_MAX];
        snprintf(path, sizeof path, "%s/%s", folder, file->name);
        FILE *written = fopen(path, "wb");
        if (written == NULL) {
            continue;
        }
        fwrite(file->bytes->bytes, 1, (size_t)file->bytes->length, written);
        fclose(written);
        id url = GRAPHICS_SEND(id (*)(id, SEL, id))(graphics_ios_class("NSURL"),
                                                     sel_registerName("fileURLWithPath:"),
                                                     graphics_ios_text(path, strlen(path)));
        GRAPHICS_SEND(void (*)(id, SEL, id))(urls, sel_registerName("addObject:"), url);
    }
    return urls;
}
#endif

// `share`: the system's share sheet with `text`, `title` and the files of
// the "share_file" requests before it. On the desktop, `text` is copied.
// Gives what it did, as `shared_as` in library/device.dst reads it.
static const char *graphics_share(const char *title, size_t title_length, const char *text,
                           size_t text_length) {
    const char *capture = getenv("DESTRIER_PHONE_CAPTURE");
    if (capture != NULL && capture[0] != '\0') {
        size_t room = title_length + text_length + 64;
        for (size_t index = 0; index < graphics_shared_count; index++) {
            room += strlen(graphics_shared_files[index].name) +
                    strlen(graphics_shared_files[index].kind) + 32;
        }
        char *line = malloc(room);
        size_t at = (size_t)snprintf(line, room, "share %.*s|%.*s|", (int)title_length, title,
                                     (int)text_length, text);
        for (size_t index = 0; index < graphics_shared_count; index++) {
            GraphicsSharedFile *file = &graphics_shared_files[index];
            at += (size_t)snprintf(line + at, room - at, "%s%s %s %lld", index > 0 ? "," : "",
                                   file->name, file->kind, (long long)file->bytes->length);
        }
        graphics_phone_captured(line);
        free(line);
        graphics_shared_forget();
        return "opened";
    }
    const char *done = "unavailable";
#if defined(__ANDROID__) && defined(DESTRIER_ANDROID_APP)
    JNIEnv *env = sdl.GetAndroidJNIEnv != NULL ? sdl.GetAndroidJNIEnv() : NULL;
    if (env != NULL) {
        done = "opened";
        jclass text_class = (*env)->FindClass(env, "java/lang/String");
        jclass bytes_class = (*env)->FindClass(env, "[B");
        jobjectArray names =
            (*env)->NewObjectArray(env, (jsize)graphics_shared_count, text_class, NULL);
        jobjectArray kinds =
            (*env)->NewObjectArray(env, (jsize)graphics_shared_count, text_class, NULL);
        jobjectArray contents =
            (*env)->NewObjectArray(env, (jsize)graphics_shared_count, bytes_class, NULL);
        for (size_t index = 0; index < graphics_shared_count; index++) {
            GraphicsSharedFile *file = &graphics_shared_files[index];
            jstring name = graphics_java_text(env, file->name, strlen(file->name));
            jstring kind = graphics_java_text(env, file->kind, strlen(file->kind));
            jbyteArray bytes = (*env)->NewByteArray(env, (jsize)file->bytes->length);
            (*env)->SetByteArrayRegion(env, bytes, 0, (jsize)file->bytes->length,
                                       (const jbyte *)file->bytes->bytes);
            (*env)->SetObjectArrayElement(env, names, (jsize)index, name);
            (*env)->SetObjectArrayElement(env, kinds, (jsize)index, kind);
            (*env)->SetObjectArrayElement(env, contents, (jsize)index, bytes);
            (*env)->DeleteLocalRef(env, name);
            (*env)->DeleteLocalRef(env, kind);
            (*env)->DeleteLocalRef(env, bytes);
        }
        jstring java_title = graphics_java_text(env, title, title_length);
        jstring java_text = graphics_java_text(env, text, text_length);
        graphics_android_call(
            "share",
            "(Ljava/lang/String;Ljava/lang/String;[Ljava/lang/String;[Ljava/lang/String;[[B)V",
            java_title, java_text, names, kinds, contents);
        (*env)->DeleteLocalRef(env, java_title);
        (*env)->DeleteLocalRef(env, java_text);
        (*env)->DeleteLocalRef(env, names);
        (*env)->DeleteLocalRef(env, kinds);
        (*env)->DeleteLocalRef(env, contents);
        (*env)->DeleteLocalRef(env, text_class);
        (*env)->DeleteLocalRef(env, bytes_class);
    }
#elif defined(DESTRIER_IOS)
    id presenter = graphics_ios_presenter();
    if (presenter != NULL) {
        done = "opened";
        void *pool = objc_autoreleasePoolPush();
        id items = graphics_ios_shared_urls();
        if (text_length > 0) {
            GRAPHICS_SEND(void (*)(id, SEL, id, unsigned long))(
                items, sel_registerName("insertObject:atIndex:"), graphics_ios_text(text, text_length),
                0);
        }
        id sheet = GRAPHICS_SEND(id (*)(id, SEL))(graphics_ios_class("UIActivityViewController"),
                                                  sel_registerName("alloc"));
        sheet = GRAPHICS_SEND(id (*)(id, SEL, id, id))(
            sheet, sel_registerName("initWithActivityItems:applicationActivities:"), items, NULL);
        if (title_length > 0) {
            // The subject of a mail.
            GRAPHICS_SEND(void (*)(id, SEL, id, id))(
                sheet, sel_registerName("setValue:forKey:"), graphics_ios_text(title, title_length),
                graphics_ios_text("subject", 7));
        }
        // On an iPad the sheet is a popover, which needs a place to point
        // at: the middle of the screen, without an arrow.
        id popover = GRAPHICS_SEND(id (*)(id, SEL))(sheet,
                                                    sel_registerName("popoverPresentationController"));
        if (popover != NULL) {
            id view = GRAPHICS_SEND(id (*)(id, SEL))(presenter, sel_registerName("view"));
            int width = 0, height = 0;
            graphics_window_size(graphics_window, &width, &height);
            GRAPHICS_SEND(void (*)(id, SEL, id))(popover, sel_registerName("setSourceView:"), view);
            CGRect middle = {{width / 2.0, height / 2.0}, {1, 1}};
            GRAPHICS_SEND(void (*)(id, SEL, CGRect))(popover, sel_registerName("setSourceRect:"),
                                                     middle);
            GRAPHICS_SEND(void (*)(id, SEL, unsigned long))(
                popover, sel_registerName("setPermittedArrowDirections:"), 0);
        }
        GRAPHICS_SEND(void (*)(id, SEL, id, bool, void *))(
            presenter, sel_registerName("presentViewController:animated:completion:"), sheet, true,
            NULL);
        GRAPHICS_SEND(void (*)(id, SEL))(sheet, sel_registerName("release"));
        GRAPHICS_SEND(void (*)(id, SEL))(items, sel_registerName("release"));
        objc_autoreleasePoolPop(pool);
    }
#else
    if (text_length > 0) {
        done = graphics_copy(text, text_length) ? "copied" : "unavailable";
    }
#endif
    graphics_shared_forget();
    return done;
}

#if !(defined(__ANDROID__) && defined(DESTRIER_ANDROID_APP)) && !defined(DESTRIER_IOS)
// Secrets kept off phones: files of the app's data folder's `secrets`
// folder, which only the user can read.
static void graphics_secret_path(char *out, size_t room, const char *key, size_t length) {
    char folder[PATH_MAX];
    snprintf(folder, sizeof folder, "%s", graphics_data_folder);
    size_t used = strlen(graphics_data_folder);
    snprintf(graphics_data_folder + used, sizeof graphics_data_folder - used, "/secrets");
    graphics_data_path(out, room, key, (int64_t)length);
    snprintf(graphics_data_folder, sizeof graphics_data_folder, "%s", folder);
}
#endif

// `save_secret`: keeps `value` under `key`.
static void graphics_save_secret(const char *key, size_t key_length, const char *value,
                                 size_t value_length) {
#if defined(__ANDROID__) && defined(DESTRIER_ANDROID_APP)
    JNIEnv *env = sdl.GetAndroidJNIEnv != NULL ? sdl.GetAndroidJNIEnv() : NULL;
    if (env == NULL) {
        return;
    }
    jstring java_key = graphics_java_text(env, key, key_length);
    jstring java_value = graphics_java_text(env, value, value_length);
    graphics_android_call("saveSecret", "(Ljava/lang/String;Ljava/lang/String;)V", java_key,
                          java_value);
    (*env)->DeleteLocalRef(env, java_key);
    (*env)->DeleteLocalRef(env, java_value);
#elif defined(DESTRIER_IOS)
    CFMutableDictionaryRef query = graphics_ios_secret_query(key, key_length);
    SecItemDelete(query);
    CFDataRef data = CFDataCreate(NULL, (const UInt8 *)value, (CFIndex)value_length);
    CFDictionarySetValue(query, kSecValueData, data);
    // Readable once the phone was unlocked after it started (so in the
    // background too), on this phone only: never in a backup elsewhere.
    CFDictionarySetValue(query, kSecAttrAccessible, kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly);
    OSStatus status = SecItemAdd(query, NULL);
    if (status != errSecSuccess) {
        fprintf(stderr, "graphics: cannot keep a secret in the Keychain (%d)\n", (int)status);
    }
    CFRelease(data);
    CFRelease(query);
#else
    char path[PATH_MAX], temporary[PATH_MAX + 32], folder[PATH_MAX];
    graphics_make_folder(graphics_data_folder);
    snprintf(folder, sizeof folder, "%s/secrets", graphics_data_folder);
    mkdir(folder, 0700);
    graphics_secret_path(path, sizeof path, key, key_length);
    snprintf(temporary, sizeof temporary, "%s.%d.new", path, (int)getpid());
    FILE *file = fopen(temporary, "wb");
    if (file == NULL) {
        fprintf(stderr, "graphics: cannot keep a secret in %s: %s\n", folder, strerror(errno));
        return;
    }
    chmod(temporary, 0600);
    bool written = fwrite(value, 1, value_length, file) == value_length;
    written = fflush(file) == 0 && written;
    written = fclose(file) == 0 && written;
    if (!written || rename(temporary, path) != 0) {
        fprintf(stderr, "graphics: cannot keep a secret in %s: %s\n", folder, strerror(errno));
        unlink(temporary);
    }
#endif
}

// `load_secret`: the secret kept under `key` as UTF-8 to free, or NULL.
static char *graphics_load_secret(const char *key, size_t key_length, size_t *length) {
#if defined(__ANDROID__) && defined(DESTRIER_ANDROID_APP)
    char *found = graphics_android_text("loadSecret", key, key_length);
    *length = found != NULL ? strlen(found) : 0;
    return found;
#elif defined(DESTRIER_IOS)
    CFMutableDictionaryRef query = graphics_ios_secret_query(key, key_length);
    CFDictionarySetValue(query, kSecReturnData, kCFBooleanTrue);
    CFDictionarySetValue(query, kSecMatchLimit, kSecMatchLimitOne);
    CFTypeRef data = NULL;
    OSStatus status = SecItemCopyMatching(query, &data);
    CFRelease(query);
    if (status != errSecSuccess || data == NULL) {
        return NULL;
    }
    *length = (size_t)CFDataGetLength(data);
    char *found = malloc(*length + 1);
    memcpy(found, CFDataGetBytePtr(data), *length);
    found[*length] = '\0';
    CFRelease(data);
    return found;
#else
    char path[PATH_MAX];
    graphics_secret_path(path, sizeof path, key, key_length);
    FILE *file = fopen(path, "rb");
    if (file == NULL) {
        return NULL;
    }
    fseek(file, 0, SEEK_END);
    long size = ftell(file);
    fseek(file, 0, SEEK_SET);
    char *found = malloc((size_t)(size > 0 ? size : 0) + 1);
    *length = size > 0 ? fread(found, 1, (size_t)size, file) : 0;
    found[*length] = '\0';
    fclose(file);
    return found;
#endif
}

// `remove_secret`: forgets the secret kept under `key`.
static void graphics_remove_secret(const char *key, size_t key_length) {
#if defined(__ANDROID__) && defined(DESTRIER_ANDROID_APP)
    JNIEnv *env = sdl.GetAndroidJNIEnv != NULL ? sdl.GetAndroidJNIEnv() : NULL;
    if (env == NULL) {
        return;
    }
    jstring java_key = graphics_java_text(env, key, key_length);
    graphics_android_call("removeSecret", "(Ljava/lang/String;)V", java_key);
    (*env)->DeleteLocalRef(env, java_key);
#elif defined(DESTRIER_IOS)
    CFMutableDictionaryRef query = graphics_ios_secret_query(key, key_length);
    SecItemDelete(query);
    CFRelease(query);
#else
    char path[PATH_MAX];
    graphics_secret_path(path, sizeof path, key, key_length);
    unlink(path);
#endif
}

// ----- The phone's features: where it is, photos --------------------------------------

// Hands `event` (allocated) to the app: later, from the loop, while a
// window is open (the answer may come from another thread); at once off
// screen (captures, tests), where it comes before the next frame.
static void graphics_device_answer(char *event) {
    if (graphics_window_open) {
        graphics_answer_later(event);
    } else {
        graphics_send(event);
        free(event);
    }
}

// Answers `position` number `number` with `text`, the lines after its
// number (see `located` in device.dst), from any thread.
static void graphics_position_answer(long long number, const char *text) {
    char *event = malloc(strlen(text) + 64);
    sprintf(event, "position\n%lld\n%s", number, text);
    graphics_device_answer(event);
}

// The MIME type of an image's bytes, from their first bytes.
static const char *graphics_image_kind(const unsigned char *bytes, size_t length) {
    if (length >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF) {
        return "image/jpeg";
    }
    if (length >= 8 && memcmp(bytes, "\x89PNG", 4) == 0) {
        return "image/png";
    }
    if (length >= 6 && memcmp(bytes, "GIF8", 4) == 0) {
        return "image/gif";
    }
    if (length >= 12 && memcmp(bytes, "RIFF", 4) == 0 && memcmp(bytes + 8, "WEBP", 4) == 0) {
        return "image/webp";
    }
    if (length >= 12 && memcmp(bytes + 4, "ftyp", 4) == 0) {
        return memcmp(bytes + 8, "avif", 4) == 0 ? "image/avif" : "image/heic";
    }
    return "application/octet-stream";
}

// Answers `take_photo` or `pick_photo` number `number` with a photo's
// bytes (`kind` NULL: found from the bytes), from any thread.
static void graphics_photo_bytes(long long number, const char *kind, const char *name,
                                 const char *bytes, size_t length) {
    String *raw = destrier_string_new(bytes, (int64_t)length);
    String *encoded = destrier_bytes_to_base64(raw, 0);
    destrier_release(raw);
    if (kind == NULL || kind[0] == '\0') {
        kind = graphics_image_kind((const unsigned char *)bytes, length);
    }
    size_t room = (size_t)encoded->length + strlen(kind) + strlen(name) + 64;
    char *event = malloc(room);
    int head = snprintf(event, room, "photo\n%lld\n1\n%s\n", number, kind);
    // The name on one line.
    size_t at = (size_t)head;
    for (const char *each = name; *each != '\0'; each++) {
        event[at++] = *each == '\n' ? ' ' : *each;
    }
    event[at++] = '\n';
    memcpy(event + at, encoded->bytes, (size_t)encoded->length);
    event[at + (size_t)encoded->length] = '\0';
    destrier_release(encoded);
    graphics_device_answer(event);
}

// Answers `take_photo` or `pick_photo` number `number` with `text`, the
// lines after its number ("2" given up, "0\nproblem\nmessage").
static void graphics_photo_answer(long long number, const char *text) {
    char *event = malloc(strlen(text) + 64);
    sprintf(event, "photo\n%lld\n%s", number, text);
    graphics_device_answer(event);
}

// Reads the image file at `path` as the photo of `number`.
static void graphics_photo_file(long long number, const char *path) {
    FILE *file = fopen(path, "rb");
    if (file == NULL) {
        char text[PATH_MAX + 64];
        snprintf(text, sizeof text, "0\nfailed\ncannot read %s: %s", path, strerror(errno));
        graphics_photo_answer(number, text);
        return;
    }
    fseek(file, 0, SEEK_END);
    long size = ftell(file);
    fseek(file, 0, SEEK_SET);
    char *bytes = malloc((size_t)(size > 0 ? size : 0) + 1);
    size_t read = size > 0 ? fread(bytes, 1, (size_t)size, file) : 0;
    fclose(file);
    const char *name = strrchr(path, '/');
    const char *other = strrchr(path, '\\');
    name = other != NULL && (name == NULL || other > name) ? other : name;
    graphics_photo_bytes(number, NULL, name != NULL ? name + 1 : path, bytes, read);
    free(bytes);
}

#if defined(__ANDROID__) && defined(DESTRIER_ANDROID_APP)
__attribute__((visibility("default"))) JNIEXPORT void JNICALL
Java_org_destrier_app_DestrierActivity_nativePosition(JNIEnv *env, jclass class, jint ticket,
                                                      jstring text) {
    (void)class;
    char *answer = graphics_java_utf8(env, text);
    graphics_position_answer((long long)ticket, answer);
    free(answer);
}

// A photo's answer: `head` is "1\nkind\nname" with `bytes`, or "2" or
// "0\nproblem\nmessage" without.
__attribute__((visibility("default"))) JNIEXPORT void JNICALL
Java_org_destrier_app_DestrierActivity_nativePhoto(JNIEnv *env, jclass class, jint ticket,
                                                   jstring head, jbyteArray bytes) {
    (void)class;
    char *answer = graphics_java_utf8(env, head);
    if (bytes != NULL && answer[0] == '1' && answer[1] == '\n') {
        char *kind = answer + 2;
        char *line = strchr(kind, '\n');
        const char *name = "photo";
        if (line != NULL) {
            *line = '\0';
            name = line + 1;
        }
        jsize length = (*env)->GetArrayLength(env, bytes);
        jbyte *held = (*env)->GetByteArrayElements(env, bytes, NULL);
        graphics_photo_bytes((long long)ticket, kind, name, (const char *)held, (size_t)length);
        (*env)->ReleaseByteArrayElements(env, bytes, held, JNI_ABORT);
    } else {
        graphics_photo_answer((long long)ticket, answer);
    }
    free(answer);
}
#endif

#ifdef DESTRIER_IOS
// The frameworks the phone's features need, loaded when first used (not
// linked: App Store checks ask apps linking CoreLocation for a reason even
// when they never ask where the phone is).
static void graphics_ios_framework(const char *name) {
    char path[256];
    snprintf(path, sizeof path, "/System/Library/Frameworks/%s.framework/%s", name, name);
    dlopen(path, RTLD_NOW | RTLD_GLOBAL);
}

// Whether the app's Info.plist has `key` (a reason the system shows).
static bool graphics_ios_declares(const char *key) {
    id bundle = GRAPHICS_SEND(id (*)(id, SEL))(graphics_ios_class("NSBundle"),
                                               sel_registerName("mainBundle"));
    id value = GRAPHICS_SEND(id (*)(id, SEL, id))(
        bundle, sel_registerName("objectForInfoDictionaryKey:"), graphics_ios_text(key, strlen(key)));
    return value != NULL;
}

// An NSString's text (borrowed).
static const char *graphics_ios_utf8(id text) {
    const char *found =
        text != NULL ? GRAPHICS_SEND(const char *(*)(id, SEL))(text, sel_registerName("UTF8String"))
                     : NULL;
    return found != NULL ? found : "";
}

// The `position` asks waiting for an answer, and the location manager.
static long long graphics_ios_positions[64];
static size_t graphics_ios_position_count = 0;
static id graphics_ios_locations = NULL;
// The photo asked for (-1: none), and the delegate of the system's
// controllers.
static long long graphics_ios_photo = -1;
static id graphics_ios_delegate = NULL;

static void graphics_ios_positions_answer(const char *text) {
    for (size_t index = 0; index < graphics_ios_position_count; index++) {
        graphics_position_answer(graphics_ios_positions[index], text);
    }
    graphics_ios_position_count = 0;
}

typedef struct {
    double latitude;
    double longitude;
} GraphicsCoordinate;

// CLLocationManagerDelegate.
static void graphics_ios_located(id self, SEL command, id manager, id locations) {
    (void)self;
    (void)command;
    (void)manager;
    id location = GRAPHICS_SEND(id (*)(id, SEL))(locations, sel_registerName("lastObject"));
    if (location == NULL) {
        return;
    }
    GraphicsCoordinate where = GRAPHICS_SEND(GraphicsCoordinate (*)(id, SEL))(
        location, sel_registerName("coordinate"));
    double accuracy =
        GRAPHICS_SEND(double (*)(id, SEL))(location, sel_registerName("horizontalAccuracy"));
    double altitude = GRAPHICS_SEND(double (*)(id, SEL))(location, sel_registerName("altitude"));
    double vertical =
        GRAPHICS_SEND(double (*)(id, SEL))(location, sel_registerName("verticalAccuracy"));
    id stamp = GRAPHICS_SEND(id (*)(id, SEL))(location, sel_registerName("timestamp"));
    double seconds =
        GRAPHICS_SEND(double (*)(id, SEL))(stamp, sel_registerName("timeIntervalSince1970"));
    char text[256], height[64] = "";
    if (vertical > 0) {
        snprintf(height, sizeof height, "%.17g", altitude);
    }
    snprintf(text, sizeof text, "1\n%.17g\n%.17g\n%.17g\n%s\n%lld", where.latitude, where.longitude,
             accuracy, height, (long long)(seconds * 1000.0));
    graphics_ios_positions_answer(text);
}

static void graphics_ios_location_failed(id self, SEL command, id manager, id error) {
    (void)self;
    (void)command;
    (void)manager;
    // kCLErrorDenied is 1; kCLErrorLocationUnknown 0.
    long code = GRAPHICS_SEND(long (*)(id, SEL))(error, sel_registerName("code"));
    id said = GRAPHICS_SEND(id (*)(id, SEL))(error, sel_registerName("localizedDescription"));
    char text[512];
    snprintf(text, sizeof text, "0\n%s\n%s", code == 1 ? "denied" : "failed",
             graphics_ios_utf8(said));
    graphics_ios_positions_answer(text);
}

// The person answered (or the app started with an answer): asks for the
// position once allowed.
static void graphics_ios_location_allowed(id self, SEL command, id manager) {
    (void)self;
    (void)command;
    if (graphics_ios_position_count == 0) {
        return;
    }
    // Not determined (0), restricted (1), denied (2), allowed (3, 4).
    int status = GRAPHICS_SEND(int (*)(id, SEL))(manager, sel_registerName("authorizationStatus"));
    if (status == 1 || status == 2) {
        graphics_ios_positions_answer("0\ndenied\nthe app is not allowed to know where the phone is");
    } else if (status >= 3) {
        GRAPHICS_SEND(void (*)(id, SEL))(manager, sel_registerName("requestLocation"));
    }
}

// The photo's bytes, once the picker's item gave them.
static void graphics_ios_photo_data(long long ticket, id data, id error, const char *name) {
    if (data == NULL) {
        char text[512];
        snprintf(text, sizeof text, "0\nfailed\n%s",
                 graphics_ios_utf8(GRAPHICS_SEND(id (*)(id, SEL))(
                     error, sel_registerName("localizedDescription"))));
        graphics_photo_answer(ticket, text);
        return;
    }
    const void *bytes = GRAPHICS_SEND(const void *(*)(id, SEL))(data, sel_registerName("bytes"));
    unsigned long length = GRAPHICS_SEND(unsigned long (*)(id, SEL))(data, sel_registerName("length"));
    graphics_photo_bytes(ticket, NULL, name, bytes, (size_t)length);
}

static void graphics_ios_dismiss(id controller) {
    GRAPHICS_SEND(void (*)(id, SEL, bool, void *))(
        controller, sel_registerName("dismissViewControllerAnimated:completion:"), true, NULL);
}

// PHPickerViewControllerDelegate: the photo chosen, or none.
static void graphics_ios_picked(id self, SEL command, id picker, id results) {
    (void)self;
    (void)command;
    graphics_ios_dismiss(picker);
    long long ticket = graphics_ios_photo;
    graphics_ios_photo = -1;
    if (ticket < 0) {
        return;
    }
    unsigned long count = GRAPHICS_SEND(unsigned long (*)(id, SEL))(results, sel_registerName("count"));
    if (count == 0) {
        graphics_photo_answer(ticket, "2");
        return;
    }
    id first = GRAPHICS_SEND(id (*)(id, SEL))(results, sel_registerName("firstObject"));
    id provider = GRAPHICS_SEND(id (*)(id, SEL))(first, sel_registerName("itemProvider"));
    const char *suggested = graphics_ios_utf8(
        GRAPHICS_SEND(id (*)(id, SEL))(provider, sel_registerName("suggestedName")));
    // A JPEG (the picker gives one, the configuration asking for the most
    // compatible form), else the image as it was kept.
    id jpeg = graphics_ios_text("public.jpeg", 11);
    bool has_jpeg = GRAPHICS_SEND(bool (*)(id, SEL, id))(
        provider, sel_registerName("hasItemConformingToTypeIdentifier:"), jpeg);
    char *name = malloc(strlen(suggested) + 16);
    sprintf(name, "%s%s", suggested[0] != '\0' ? suggested : "photo", has_jpeg ? ".jpg" : "");
    void (^loaded)(id, id) = ^(id data, id error) {
        graphics_ios_photo_data(ticket, data, error, name);
        free(name);
    };
    GRAPHICS_SEND(id (*)(id, SEL, id, void *))(
        provider, sel_registerName("loadDataRepresentationForTypeIdentifier:completionHandler:"),
        has_jpeg ? jpeg : graphics_ios_text("public.image", 12), (void *)loaded);
}

id UIImageJPEGRepresentation(id image, double quality);

// UIImagePickerControllerDelegate: the photo taken.
static void graphics_ios_taken(id self, SEL command, id picker, id info) {
    (void)self;
    (void)command;
    graphics_ios_dismiss(picker);
    long long ticket = graphics_ios_photo;
    graphics_ios_photo = -1;
    if (ticket < 0) {
        return;
    }
    id image = GRAPHICS_SEND(id (*)(id, SEL, id))(
        info, sel_registerName("objectForKey:"),
        graphics_ios_text("UIImagePickerControllerOriginalImage", 36));
    id data = image != NULL ? UIImageJPEGRepresentation(image, 0.9) : NULL;
    if (data == NULL) {
        graphics_photo_answer(ticket, "0\nfailed\nthe camera gave no picture");
        return;
    }
    graphics_ios_photo_data(ticket, data, NULL, "photo.jpg");
}

static void graphics_ios_untaken(id self, SEL command, id picker) {
    (void)self;
    (void)command;
    graphics_ios_dismiss(picker);
    if (graphics_ios_photo >= 0) {
        graphics_photo_answer(graphics_ios_photo, "2");
    }
    graphics_ios_photo = -1;
}

// The one delegate of the location manager and the photo controllers.
static id graphics_ios_device_delegate(void) {
    if (graphics_ios_delegate != NULL) {
        return graphics_ios_delegate;
    }
    Class made = objc_allocateClassPair((Class)graphics_ios_class("NSObject"),
                                        "DestrierDeviceDelegate", 0);
    if (made != NULL) {
        class_addMethod(made, sel_registerName("locationManager:didUpdateLocations:"),
                        (IMP)graphics_ios_located, "v@:@@");
        class_addMethod(made, sel_registerName("locationManager:didFailWithError:"),
                        (IMP)graphics_ios_location_failed, "v@:@@");
        class_addMethod(made, sel_registerName("locationManagerDidChangeAuthorization:"),
                        (IMP)graphics_ios_location_allowed, "v@:@");
        class_addMethod(made, sel_registerName("picker:didFinishPicking:"),
                        (IMP)graphics_ios_picked, "v@:@@");
        class_addMethod(made, sel_registerName("imagePickerController:didFinishPickingMediaWithInfo:"),
                        (IMP)graphics_ios_taken, "v@:@@");
        class_addMethod(made, sel_registerName("imagePickerControllerDidCancel:"),
                        (IMP)graphics_ios_untaken, "v@:@");
        const char *protocols[] = {"CLLocationManagerDelegate", "PHPickerViewControllerDelegate",
                                   "UIImagePickerControllerDelegate",
                                   "UINavigationControllerDelegate"};
        for (size_t index = 0; index < sizeof protocols / sizeof *protocols; index++) {
            Protocol *protocol = objc_getProtocol(protocols[index]);
            if (protocol != NULL) {
                class_addProtocol(made, protocol);
            }
        }
        objc_registerClassPair(made);
    } else {
        made = objc_getClass("DestrierDeviceDelegate");
    }
    graphics_ios_delegate = GRAPHICS_SEND(id (*)(id, SEL))((id)made, sel_registerName("new"));
    return graphics_ios_delegate;
}
#endif

#if !(defined(__ANDROID__) && defined(DESTRIER_ANDROID_APP)) && !defined(DESTRIER_IOS)
// The desktop's file dialog's answer (`pick_photo`), on any thread.
static void graphics_photo_chosen(void *data, const char *const *files, int filter) {
    (void)filter;
    long long number = (long long)(intptr_t)data;
    if (files == NULL) {
        graphics_photo_answer(number, "0\nfailed\nthe file dialog could not open");
    } else if (files[0] == NULL) {
        graphics_photo_answer(number, "2");
    } else {
        graphics_photo_file(number, files[0]);
    }
}
#endif

// ----- The phone's features: push notifications -------------------------------------

// Answers `ask_push` number `number` with `text`, the lines after its
// number (see `push_token` in device.dst), from any thread.
static void graphics_push_token_answer(long long number, const char *text) {
    char *event = malloc(strlen(text) + 64);
    sprintf(event, "push_token\n%lld\n%s", number, text);
    graphics_device_answer(event);
}

// A notification came: `json` written as `format` ("apple" or "plain", see
// `pushed` in device.dst); `opened` when the person tapped it. On a phone
// it may come before the app runs (it was opened by the tap): it waits
// for the app's loop.
static void graphics_pushed(bool opened, const char *format, const char *json) {
    char *event = malloc(strlen(json) + strlen(format) + 32);
    sprintf(event, "push\n0\n%d\n%s\n%s", opened ? 1 : 0, format, json);
    if (graphics_phone) {
        graphics_answer_later(event);
    } else {
        graphics_device_answer(event);
    }
}

#ifdef DESTRIER_IOS
// The `ask_push` waiting for its token (-1: none).
static long long graphics_ios_push_asked = -1;

// A block as the runtime lays it out: its function comes after a pointer
// and two ints.
typedef struct {
    void *isa;
    int flags;
    int reserved;
    void (*invoke)(void *, ...);
} GraphicsBlock;

static void graphics_ios_push_answer(const char *text) {
    if (graphics_ios_push_asked >= 0) {
        graphics_push_token_answer(graphics_ios_push_asked, text);
        graphics_ios_push_asked = -1;
    }
}

// The app delegate's: the token came, as bytes, written in hex after the
// service it belongs to (DestrierPushEnvironment, from the provisioning
// profile's aps-environment).
static void graphics_ios_push_registered(id self, SEL command, id application, id token) {
    (void)self;
    (void)command;
    (void)application;
    const unsigned char *bytes =
        GRAPHICS_SEND(const void *(*)(id, SEL))(token, sel_registerName("bytes"));
    unsigned long length = GRAPHICS_SEND(unsigned long (*)(id, SEL))(token, sel_registerName("length"));
    id bundle = GRAPHICS_SEND(id (*)(id, SEL))(graphics_ios_class("NSBundle"),
                                               sel_registerName("mainBundle"));
    id kind = GRAPHICS_SEND(id (*)(id, SEL, id))(
        bundle, sel_registerName("objectForInfoDictionaryKey:"),
        graphics_ios_text("DestrierPushEnvironment", 23));
    const char *environment = kind != NULL ? graphics_ios_utf8(kind) : "development";
    char *text = malloc(2 * length + strlen(environment) + 16);
    int at = sprintf(text, "1\napple:%s:", environment);
    for (unsigned long index = 0; index < length; index++) {
        at += sprintf(text + at, "%02x", bytes[index]);
    }
    graphics_ios_push_answer(text);
    free(text);
}

static void graphics_ios_push_refused(id self, SEL command, id application, id problem) {
    (void)self;
    (void)command;
    (void)application;
    id described = GRAPHICS_SEND(id (*)(id, SEL))(problem, sel_registerName("localizedDescription"));
    const char *message = graphics_ios_utf8(described);
    // No aps-environment: the profile does not allow push notifications.
    bool unallowed = strstr(message, "aps-environment") != NULL;
    char *text = malloc(strlen(message) + 32);
    sprintf(text, "0\n%s\n%s", unallowed ? "unavailable" : "failed", message);
    graphics_ios_push_answer(text);
    free(text);
}

// A notification's payload as JSON text (allocated).
static char *graphics_ios_payload(id payload) {
    id data = payload == NULL ? NULL
                              : GRAPHICS_SEND(id (*)(id, SEL, id, unsigned long, id *))(
                                    graphics_ios_class("NSJSONSerialization"),
                                    sel_registerName("dataWithJSONObject:options:error:"), payload,
                                    0, NULL);
    if (data == NULL) {
        return strdup("{}");
    }
    const char *bytes = GRAPHICS_SEND(const void *(*)(id, SEL))(data, sel_registerName("bytes"));
    unsigned long length = GRAPHICS_SEND(unsigned long (*)(id, SEL))(data, sel_registerName("length"));
    char *text = malloc(length + 1);
    memcpy(text, bytes, length);
    text[length] = '\0';
    return text;
}

// The payload of a notification the center shows, when it came from the
// app's server (not `notify_at`'s); NULL otherwise.
static id graphics_ios_remote_payload(id notification) {
    id request = GRAPHICS_SEND(id (*)(id, SEL))(notification, sel_registerName("request"));
    id trigger = GRAPHICS_SEND(id (*)(id, SEL))(request, sel_registerName("trigger"));
    id remote = graphics_ios_class("UNPushNotificationTrigger");
    if (trigger == NULL || remote == NULL ||
        !GRAPHICS_SEND(bool (*)(id, SEL, id))(trigger, sel_registerName("isKindOfClass:"), remote)) {
        return NULL;
    }
    id content = GRAPHICS_SEND(id (*)(id, SEL))(request, sel_registerName("content"));
    return GRAPHICS_SEND(id (*)(id, SEL))(content, sel_registerName("userInfo"));
}

// The center's delegate: a notification came while the app is in front
// (shown as the app wants, by `on_push`: the phone shows nothing), or the
// person tapped one.
static void graphics_ios_will_present(id self, SEL command, id center, id notification,
                                      void *done) {
    (void)self;
    (void)command;
    (void)center;
    id payload = graphics_ios_remote_payload(notification);
    if (payload != NULL) {
        char *json = graphics_ios_payload(payload);
        graphics_pushed(false, "apple", json);
        free(json);
    }
    GraphicsBlock *block = done;
    ((void (*)(void *, unsigned long))block->invoke)(block, 0);
}

static void graphics_ios_tapped(id self, SEL command, id center, id response, void *done) {
    (void)self;
    (void)command;
    (void)center;
    id notification = GRAPHICS_SEND(id (*)(id, SEL))(response, sel_registerName("notification"));
    id payload = graphics_ios_remote_payload(notification);
    if (payload != NULL) {
        char *json = graphics_ios_payload(payload);
        graphics_pushed(true, "apple", json);
        free(json);
    }
    GraphicsBlock *block = done;
    ((void (*)(void *))block->invoke)(block);
}

// The app delegate's: a notification that shows nothing came (the app
// running, or woken in the background for it).
static void graphics_ios_push_data(id self, SEL command, id application, id payload, void *done) {
    (void)self;
    (void)command;
    (void)application;
    char *json = graphics_ios_payload(payload);
    graphics_pushed(false, "apple", json);
    free(json);
    // UIBackgroundFetchResultNewData.
    GraphicsBlock *block = done;
    ((void (*)(void *, unsigned long))block->invoke)(block, 0);
}

// Before UIKit starts: the notification center's delegate, which must be
// there before the app finishes launching to hear of the tap that opened
// it, and the token's methods on SDL's app delegate.
static void graphics_ios_early(void) {
    graphics_ios_framework("UserNotifications");
    Class application = objc_getClass("SDLUIKitDelegate");
    if (application != NULL) {
        class_addMethod(application,
                        sel_registerName("application:didRegisterForRemoteNotificationsWithDeviceToken:"),
                        (IMP)graphics_ios_push_registered, "v@:@@");
        class_addMethod(application,
                        sel_registerName("application:didFailToRegisterForRemoteNotificationsWithError:"),
                        (IMP)graphics_ios_push_refused, "v@:@@");
        class_addMethod(
            application,
            sel_registerName("application:didReceiveRemoteNotification:fetchCompletionHandler:"),
            (IMP)graphics_ios_push_data, "v@:@@@?");
    }
    Class made = objc_allocateClassPair((Class)graphics_ios_class("NSObject"),
                                        "DestrierNotificationDelegate", 0);
    if (made == NULL) {
        return;
    }
    class_addMethod(made,
                    sel_registerName("userNotificationCenter:willPresentNotification:"
                                     "withCompletionHandler:"),
                    (IMP)graphics_ios_will_present, "v@:@@@?");
    class_addMethod(made,
                    sel_registerName("userNotificationCenter:didReceiveNotificationResponse:"
                                     "withCompletionHandler:"),
                    (IMP)graphics_ios_tapped, "v@:@@@?");
    Protocol *protocol = objc_getProtocol("UNUserNotificationCenterDelegate");
    if (protocol != NULL) {
        class_addProtocol(made, protocol);
    }
    objc_registerClassPair(made);
    id center = graphics_ios_notifications();
    if (center != NULL) {
        // The center keeps its delegate weakly: this one lives as long as
        // the app.
        id delegate = GRAPHICS_SEND(id (*)(id, SEL))((id)made, sel_registerName("new"));
        GRAPHICS_SEND(void (*)(id, SEL, id))(center, sel_registerName("setDelegate:"), delegate);
    }
}
#endif

#if defined(__ANDROID__) && defined(DESTRIER_ANDROID_APP)
__attribute__((visibility("default"))) JNIEXPORT void JNICALL
Java_org_destrier_app_DestrierActivity_nativePushToken(JNIEnv *env, jclass class, jint ticket,
                                                       jstring text) {
    (void)class;
    char *answer = graphics_java_utf8(env, text);
    graphics_push_token_answer((long long)ticket, answer);
    free(answer);
}

// A notification (DestrierPush): its title, body and data as "plain" JSON.
__attribute__((visibility("default"))) JNIEXPORT void JNICALL
Java_org_destrier_app_DestrierActivity_nativePush(JNIEnv *env, jclass class, jboolean opened,
                                                  jstring json) {
    (void)class;
    char *text = graphics_java_utf8(env, json);
    graphics_pushed(opened, "plain", text);
    free(text);
}
#endif

// `ask_push`: answers `number` with the app's push token.
static void graphics_push(long long number) {
    if (graphics_phone_captured("ask_push")) {
        // DESTRIER_PUSH_TOKEN is the token, and DESTRIER_PUSH_ARRIVES a
        // notification ("plain" JSON) that comes then, in tests.
        const char *token = getenv("DESTRIER_PUSH_TOKEN");
        if (token != NULL && token[0] != '\0') {
            char *text = malloc(strlen(token) + 4);
            sprintf(text, "1\n%s", token);
            graphics_push_token_answer(number, text);
            free(text);
        } else {
            graphics_push_token_answer(number, "0\nunavailable\nno push in a capture");
        }
        const char *arrives = getenv("DESTRIER_PUSH_ARRIVES");
        if (arrives != NULL && arrives[0] != '\0') {
            graphics_pushed(false, "plain", arrives);
        }
        return;
    }
#if defined(__ANDROID__) && defined(DESTRIER_ANDROID_APP)
    graphics_android_call("askPush", "(I)V", (jint)number);
#elif defined(DESTRIER_IOS)
    if (graphics_ios_push_asked >= 0) {
        graphics_push_token_answer(number, "0\nfailed\nthe token is being asked for already");
        return;
    }
    graphics_ios_push_asked = number;
    // The token comes whether or not the person allows notifications to
    // show (those that show nothing still come): it is asked for at once,
    // beside the question.
    id application = GRAPHICS_SEND(id (*)(id, SEL))(graphics_ios_class("UIApplication"),
                                                    sel_registerName("sharedApplication"));
    GRAPHICS_SEND(void (*)(id, SEL))(application, sel_registerName("registerForRemoteNotifications"));
    id center = graphics_ios_notifications();
    if (center != NULL) {
        void (^asked)(bool, id) = ^(bool granted, id problem) {
            (void)granted;
            (void)problem;
        };
        // Alerts, sounds and badges.
        GRAPHICS_SEND(void (*)(id, SEL, unsigned long, void *))(
            center, sel_registerName("requestAuthorizationWithOptions:completionHandler:"), 7,
            (void *)asked);
    }
#else
    graphics_push_token_answer(number, "0\nunavailable\npush notifications come to phone apps");
#endif
}

// `position`: answers `number` with where the phone is (`precise`: as
// precisely as it can).
static void graphics_position(long long number, bool precise) {
    char line[64];
    snprintf(line, sizeof line, "position %s", precise ? "precise" : "rough");
    if (graphics_phone_captured(line)) {
        graphics_position_answer(number, "0\nunavailable\nno location in a capture");
        return;
    }
#if defined(__ANDROID__) && defined(DESTRIER_ANDROID_APP)
    graphics_android_call("requestPosition", "(IZ)V", (jint)number, (jboolean)precise);
#elif defined(DESTRIER_IOS)
    if (!graphics_ios_declares("NSLocationWhenInUseUsageDescription")) {
        graphics_position_answer(number, "0\ndenied\nthe app gives no reason to know where the "
                                         "phone is: add `location_reason` to `[bundle]`");
        return;
    }
    if (graphics_ios_position_count == sizeof graphics_ios_positions / sizeof *graphics_ios_positions) {
        graphics_position_answer(number, "0\nfailed\ntoo many positions asked at once");
        return;
    }
    graphics_ios_framework("CoreLocation");
    if (graphics_ios_locations == NULL) {
        graphics_ios_locations = GRAPHICS_SEND(id (*)(id, SEL))(
            graphics_ios_class("CLLocationManager"), sel_registerName("new"));
        if (graphics_ios_locations == NULL) {
            graphics_position_answer(number, "0\nunavailable\nthis phone cannot tell where it is");
            return;
        }
        GRAPHICS_SEND(void (*)(id, SEL, id))(graphics_ios_locations, sel_registerName("setDelegate:"),
                                             graphics_ios_device_delegate());
    }
    // kCLLocationAccuracyBest, or a hundred meters.
    GRAPHICS_SEND(void (*)(id, SEL, double))(
        graphics_ios_locations, sel_registerName("setDesiredAccuracy:"), precise ? -1.0 : 100.0);
    graphics_ios_positions[graphics_ios_position_count++] = number;
    int status = GRAPHICS_SEND(int (*)(id, SEL))(graphics_ios_locations,
                                                 sel_registerName("authorizationStatus"));
    if (status == 0) {
        GRAPHICS_SEND(void (*)(id, SEL))(graphics_ios_locations,
                                         sel_registerName("requestWhenInUseAuthorization"));
    } else {
        graphics_ios_location_allowed(NULL, NULL, graphics_ios_locations);
    }
#else
    (void)precise;
    graphics_position_answer(number, "0\nunavailable\nthere is no location on the desktop");
#endif
}

// ----- The menu bar (`App.menus` of `ui`) -------------------------------------------

#if defined(__APPLE__) && !defined(DESTRIER_IOS)
// How many of the app's menus are in the bar, after the app's own menu.
static int graphics_menu_count = 0;
static GraphicsObject graphics_menu_target = NULL;

// An item was chosen: its place is its represented object.
static void graphics_menu_chosen(GraphicsObject self, void *selector, GraphicsObject item) {
    (void)self;
    (void)selector;
    GraphicsObject place = GRAPHICS_MSG(GraphicsObject (*)(GraphicsObject, void *))(
        item, graphics_objc.selector("representedObject"));
    const char *text =
        place == NULL ? ""
                      : GRAPHICS_MSG(const char *(*)(GraphicsObject, void *))(
                            place, graphics_objc.selector("UTF8String"));
    char *event = malloc(strlen(text) + 8);
    sprintf(event, "menu\n%s", text);
    graphics_answer_later(event);
}

static GraphicsObject graphics_menu_new(const char *title) {
    GraphicsObject menu = GRAPHICS_MSG(GraphicsObject (*)(GraphicsObject, void *))(
        graphics_objc.get_class("NSMenu"), graphics_objc.selector("alloc"));
    menu = GRAPHICS_MSG(GraphicsObject (*)(GraphicsObject, void *, GraphicsObject))(
        menu, graphics_objc.selector("initWithTitle:"), graphics_objc_text(title));
    GRAPHICS_MSG(void (*)(GraphicsObject, void *, bool))(
        menu, graphics_objc.selector("setAutoenablesItems:"), false);
    return GRAPHICS_MSG(GraphicsObject (*)(GraphicsObject, void *))(
        menu, graphics_objc.selector("autorelease"));
}

// The character AppKit knows the key named `name` by.
static const char *graphics_menu_key(const char *name) {
    static const struct {
        const char *name;
        const char *key;
    } keys[] = {
        {"Up", "\xEF\x9C\x80"},   {"Down", "\xEF\x9C\x81"}, {"Left", "\xEF\x9C\x82"},
        {"Right", "\xEF\x9C\x83"}, {"Enter", "\r"},         {"Backspace", "\b"},
        {"Space", " "},             {"Escape", "\x1B"},      {"Tab", "\t"},
    };
    for (size_t at = 0; at < sizeof keys / sizeof *keys; at++) {
        if (strcmp(keys[at].name, name) == 0) {
            return keys[at].key;
        }
    }
    return strlen(name) == 1 ? name : "";
}

static GraphicsObject graphics_menu_item(const char *label, const char *key, void *action) {
    GraphicsObject item = GRAPHICS_MSG(GraphicsObject (*)(GraphicsObject, void *))(
        graphics_objc.get_class("NSMenuItem"), graphics_objc.selector("alloc"));
    item = GRAPHICS_MSG(GraphicsObject (*)(GraphicsObject, void *, GraphicsObject, void *,
                                           GraphicsObject))(
        item, graphics_objc.selector("initWithTitle:action:keyEquivalent:"),
        graphics_objc_text(label), action, graphics_objc_text(key));
    return GRAPHICS_MSG(GraphicsObject (*)(GraphicsObject, void *))(
        item, graphics_objc.selector("autorelease"));
}

// Puts the menus of `lines` (see `menu_lines` in ui.dst) in the system's
// menu bar, in place of those before, after the app's own menu, which SDL
// made (About, Hide, Quit) and before its Window and View.
static void graphics_menu_show(char *lines) {
    graphics_objc_load();
    if (graphics_objc.send == NULL || graphics_objc.get_class("NSApplication") == NULL) {
        return;
    }
    GraphicsObject pool = graphics_objc_pool();
    GraphicsObject app = GRAPHICS_MSG(GraphicsObject (*)(GraphicsObject, void *))(
        graphics_objc.get_class("NSApplication"), graphics_objc.selector("sharedApplication"));
    GraphicsObject bar = GRAPHICS_MSG(GraphicsObject (*)(GraphicsObject, void *))(
        app, graphics_objc.selector("mainMenu"));
    if (bar == NULL) {
        graphics_objc_drain(pool);
        return;
    }
    if (graphics_menu_target == NULL) {
        GraphicsObject made = graphics_objc.allocate_class(graphics_objc.get_class("NSObject"),
                                                           "DestrierMenuTarget", 0);
        if (made != NULL) {
            graphics_objc.add_method(made, graphics_objc.selector("destrierChoose:"),
                                     (void *)graphics_menu_chosen, "v@:@");
            graphics_objc.register_class(made);
            graphics_menu_target = GRAPHICS_MSG(GraphicsObject (*)(GraphicsObject, void *))(
                made, graphics_objc.selector("new"));
        }
    }
    long there = GRAPHICS_MSG(long (*)(GraphicsObject, void *))(
        bar, graphics_objc.selector("numberOfItems"));
    long first = there > 0 ? 1 : 0;
    for (; graphics_menu_count > 0; graphics_menu_count--) {
        GRAPHICS_MSG(void (*)(GraphicsObject, void *, long))(
            bar, graphics_objc.selector("removeItemAtIndex:"), first);
    }
    // The menu open at each depth; an item goes into the one above it.
    GraphicsObject menus[16] = {0};
    char *rest = lines;
    for (char *line = strsep(&rest, "\n"); line != NULL; line = strsep(&rest, "\n")) {
        char *place = strsep(&line, "\t");
        char *kind = strsep(&line, "\t");
        char *label = strsep(&line, "\t");
        char *key = strsep(&line, "\t");
        const char *flags = line != NULL ? line : "";
        if (key == NULL) {
            continue;
        }
        size_t depth = 0;
        for (const char *at = place; *at != '\0'; at++) {
            depth += *at == '/';
        }
        if (depth >= sizeof menus / sizeof *menus || (depth > 0 && menus[depth - 1] == NULL)) {
            continue;
        }
        GraphicsObject item;
        if (strcmp(kind, "line") == 0) {
            item = GRAPHICS_MSG(GraphicsObject (*)(GraphicsObject, void *))(
                graphics_objc.get_class("NSMenuItem"), graphics_objc.selector("separatorItem"));
        } else if (strcmp(kind, "menu") == 0) {
            item = graphics_menu_item(label, "", NULL);
            menus[depth] = graphics_menu_new(label);
            GRAPHICS_MSG(void (*)(GraphicsObject, void *, GraphicsObject))(
                item, graphics_objc.selector("setSubmenu:"), menus[depth]);
        } else {
            item = graphics_menu_item(label, graphics_menu_key(key),
                                      graphics_objc.selector("destrierChoose:"));
            GRAPHICS_MSG(void (*)(GraphicsObject, void *, GraphicsObject))(
                item, graphics_objc.selector("setTarget:"), graphics_menu_target);
            GRAPHICS_MSG(void (*)(GraphicsObject, void *, GraphicsObject))(
                item, graphics_objc.selector("setRepresentedObject:"), graphics_objc_text(place));
            // NSEventModifierFlagCommand, and Shift.
            GRAPHICS_MSG(void (*)(GraphicsObject, void *, unsigned long))(
                item, graphics_objc.selector("setKeyEquivalentModifierMask:"),
                1ul << 20 | (strchr(flags, 's') != NULL ? 1ul << 17 : 0));
            GRAPHICS_MSG(void (*)(GraphicsObject, void *, bool))(
                item, graphics_objc.selector("setEnabled:"), strchr(flags, 'd') == NULL);
            GRAPHICS_MSG(void (*)(GraphicsObject, void *, long))(
                item, graphics_objc.selector("setState:"), strchr(flags, 'c') != NULL);
        }
        if (depth > 0) {
            GRAPHICS_MSG(void (*)(GraphicsObject, void *, GraphicsObject))(
                menus[depth - 1], graphics_objc.selector("addItem:"), item);
        } else {
            GRAPHICS_MSG(void (*)(GraphicsObject, void *, GraphicsObject, long))(
                bar, graphics_objc.selector("insertItem:atIndex:"), item,
                first + graphics_menu_count);
            graphics_menu_count++;
        }
    }
    graphics_objc_drain(pool);
}
#endif

static void graphics_menu_bar(const char *text, size_t length) {
    char *lines = strndup(text, length);
    // DESTRIER_MENU_CAPTURE: a file the menus are written in, and
    // DESTRIER_MENU_CHOOSES the place of an item chosen then, in tests.
    const char *capture = getenv("DESTRIER_MENU_CAPTURE");
    if (capture != NULL) {
        FILE *file = fopen(capture, "a");
        if (file != NULL) {
            fprintf(file, "%s\n\n", lines);
            fclose(file);
        }
        static bool chosen = false;
        const char *place = getenv("DESTRIER_MENU_CHOOSES");
        if (place != NULL && !chosen) {
            chosen = true;
            char event[64];
            snprintf(event, sizeof event, "menu\n%s", place);
            graphics_send(event);
        }
    } else {
#if defined(__APPLE__) && !defined(DESTRIER_IOS)
        graphics_menu_show(lines);
#endif
    }
    free(lines);
}

// `record` and `stop_recording`, in microphone.c.
static void graphics_record(long long number);
static void graphics_stop_recording(void);

// `take_photo` (`camera`) and `pick_photo`: answers `number` with a photo.
static void graphics_photo(long long number, bool camera) {
    char line[64];
    snprintf(line, sizeof line, "photo %s", camera ? "camera" : "library");
    if (graphics_phone_captured(line)) {
        // DESTRIER_PHOTO_CAPTURE names the file chosen, in tests.
        const char *chosen = getenv("DESTRIER_PHOTO_CAPTURE");
        if (chosen != NULL && chosen[0] != '\0' && !camera) {
            graphics_photo_file(number, chosen);
        } else {
            graphics_photo_answer(number, camera ? "0\nunavailable\nno camera in a capture" : "2");
        }
        return;
    }
#if defined(__ANDROID__) && defined(DESTRIER_ANDROID_APP)
    graphics_android_call("choosePhoto", "(IZ)V", (jint)number, (jboolean)camera);
#elif defined(DESTRIER_IOS)
    id presenter = graphics_ios_presenter();
    if (graphics_ios_photo >= 0 || presenter == NULL) {
        graphics_photo_answer(number, "0\nfailed\na photo is being chosen already");
        return;
    }
    void *pool = objc_autoreleasePoolPush();
    id controller = NULL;
    if (camera) {
        // UIImagePickerControllerSourceTypeCamera.
        bool has = GRAPHICS_SEND(bool (*)(id, SEL, long))(
            graphics_ios_class("UIImagePickerController"),
            sel_registerName("isSourceTypeAvailable:"), 1);
        if (!has) {
            graphics_photo_answer(number, "0\nunavailable\nthis phone has no camera");
        } else if (!graphics_ios_declares("DestrierUsesCamera")) {
            // Not NSCameraUsageDescription: every app has that one, for SDL.
            graphics_photo_answer(number, "0\ndenied\nthe app gives no reason to use the camera: "
                                          "add `camera_reason` to `[bundle]`");
        } else {
            controller = GRAPHICS_SEND(id (*)(id, SEL))(graphics_ios_class("UIImagePickerController"),
                                                        sel_registerName("new"));
            GRAPHICS_SEND(void (*)(id, SEL, long))(controller, sel_registerName("setSourceType:"), 1);
        }
    } else {
        graphics_ios_framework("PhotosUI");
        id configuration = GRAPHICS_SEND(id (*)(id, SEL))(
            graphics_ios_class("PHPickerConfiguration"), sel_registerName("new"));
        if (configuration == NULL) {
            graphics_photo_answer(number, "0\nunavailable\nthis phone has no photo picker");
        } else {
            id images = GRAPHICS_SEND(id (*)(id, SEL))(graphics_ios_class("PHPickerFilter"),
                                                       sel_registerName("imagesFilter"));
            GRAPHICS_SEND(void (*)(id, SEL, id))(configuration, sel_registerName("setFilter:"), images);
            GRAPHICS_SEND(void (*)(id, SEL, long))(configuration,
                                                   sel_registerName("setSelectionLimit:"), 1);
            // PHPickerConfigurationAssetRepresentationModeCompatible.
            GRAPHICS_SEND(void (*)(id, SEL, long))(
                configuration, sel_registerName("setPreferredAssetRepresentationMode:"), 2);
            controller = GRAPHICS_SEND(id (*)(id, SEL))(graphics_ios_class("PHPickerViewController"),
                                                        sel_registerName("alloc"));
            controller = GRAPHICS_SEND(id (*)(id, SEL, id))(
                controller, sel_registerName("initWithConfiguration:"), configuration);
            GRAPHICS_SEND(void (*)(id, SEL))(configuration, sel_registerName("release"));
        }
    }
    if (controller != NULL) {
        graphics_ios_photo = number;
        GRAPHICS_SEND(void (*)(id, SEL, id))(controller, sel_registerName("setDelegate:"),
                                             graphics_ios_device_delegate());
        GRAPHICS_SEND(void (*)(id, SEL, id, bool, void *))(
            presenter, sel_registerName("presentViewController:animated:completion:"), controller,
            true, NULL);
        GRAPHICS_SEND(void (*)(id, SEL))(controller, sel_registerName("release"));
    }
    objc_autoreleasePoolPop(pool);
#else
    if (camera) {
        graphics_photo_answer(number, "0\nunavailable\nthere is no camera on the desktop");
    } else if (sdl.ShowOpenFileDialog == NULL || !graphics_window_open) {
        graphics_photo_answer(number, "0\nunavailable\nthere is no file dialog here");
    } else {
        static const struct {
            const char *name;
            const char *pattern;
        } images[] = {{"Images", "jpg;jpeg;png;gif;webp;heic;avif"}};
        sdl.ShowOpenFileDialog(graphics_photo_chosen, (void *)(intptr_t)number, graphics_window,
                               images, 1, NULL, false);
    }
#endif
}

// ----- Gamepads (`on_gamepad`, `rumble`) -------------------------------------------
//
// Each gamepad SDL tells of is opened and given the smallest number free,
// its "pad" events naming it by that number: "pad connected number name",
// "pad disconnected number", "pad button number button 1/0" and "pad axis
// number axis value" (SDL's numbers of buttons and axes; sticks from -1 to
// 1, triggers from 0 to 1). DESTRIER_PAD_CAPTURE: "connected 0 Name;button
// 0 0 1;...", events sent as a captured app starts (tests).

#define GRAPHICS_PADS 16

static struct {
    uint32_t instance;
    void *gamepad;
} graphics_pads[GRAPHICS_PADS];

static int graphics_pad_slot(uint32_t instance) {
    for (int slot = 0; slot < GRAPHICS_PADS; slot++) {
        if (graphics_pads[slot].gamepad != NULL && graphics_pads[slot].instance == instance) {
            return slot;
        }
    }
    return -1;
}

// Gives the news of an SDL gamepad event as a "pad" event (in `out`), or
// false when it is none of the app's.
static bool graphics_pad_event(const SDLEvent *happened, char *out, size_t room) {
    switch (happened->type) {
    case SDL_EVENT_GAMEPAD_ADDED_TYPE: {
        if (graphics_pad_slot(happened->pad_device.which) >= 0 || sdl.OpenGamepad == NULL) {
            return false;
        }
        int slot = 0;
        while (slot < GRAPHICS_PADS && graphics_pads[slot].gamepad != NULL) {
            slot++;
        }
        if (slot == GRAPHICS_PADS) {
            return false;
        }
        void *gamepad = sdl.OpenGamepad(happened->pad_device.which);
        if (gamepad == NULL) {
            return false;
        }
        graphics_pads[slot].instance = happened->pad_device.which;
        graphics_pads[slot].gamepad = gamepad;
        const char *given = sdl.GetGamepadName != NULL ? sdl.GetGamepadName(gamepad) : NULL;
        // Its name, on one line.
        char name[256];
        snprintf(name, sizeof name, "%s", given != NULL ? given : "Gamepad");
        for (char *at = name; *at != '\0'; at++) {
            if (*at == '\n' || *at == '\r') {
                *at = ' ';
            }
        }
        snprintf(out, room, "pad\nconnected\n%d\n%s", slot, name);
        return true;
    }
    case SDL_EVENT_GAMEPAD_REMOVED_TYPE: {
        int slot = graphics_pad_slot(happened->pad_device.which);
        if (slot < 0) {
            return false;
        }
        sdl.CloseGamepad(graphics_pads[slot].gamepad);
        graphics_pads[slot].gamepad = NULL;
        snprintf(out, room, "pad\ndisconnected\n%d", slot);
        return true;
    }
    case SDL_EVENT_GAMEPAD_BUTTON_DOWN_TYPE:
    case SDL_EVENT_GAMEPAD_BUTTON_UP_TYPE: {
        int slot = graphics_pad_slot(happened->pad_button.which);
        if (slot < 0) {
            return false;
        }
        snprintf(out, room, "pad\nbutton\n%d\n%d\n%d", slot, happened->pad_button.button,
                 happened->type == SDL_EVENT_GAMEPAD_BUTTON_DOWN_TYPE ? 1 : 0);
        return true;
    }
    case SDL_EVENT_GAMEPAD_AXIS_MOTION_TYPE: {
        int slot = graphics_pad_slot(happened->pad_axis.which);
        if (slot < 0) {
            return false;
        }
        double value = happened->pad_axis.value / 32767.0;
        value = value < -1 ? -1 : value > 1 ? 1 : value;
        snprintf(out, room, "pad\naxis\n%d\n%d\n%.6g", slot, happened->pad_axis.axis, value);
        return true;
    }
    default:
        return false;
    }
}

// `rumble`: "pad strength milliseconds".
static void graphics_rumble(const char *asked) {
    int pad = 0, milliseconds = 0;
    double strength = 0;
    if (sscanf(asked, "%d %lf %d", &pad, &strength, &milliseconds) != 3 || pad < 0 ||
        pad >= GRAPHICS_PADS || graphics_pads[pad].gamepad == NULL || sdl.RumbleGamepad == NULL) {
        return;
    }
    strength = strength < 0 ? 0 : strength > 1 ? 1 : strength;
    uint16_t level = (uint16_t)(strength * 65535.0);
    sdl.RumbleGamepad(graphics_pads[pad].gamepad, level, level,
                      milliseconds > 0 ? (uint32_t)milliseconds : 0);
}

// The events of DESTRIER_PAD_CAPTURE (tests).
static void graphics_pad_capture(void) {
    const char *given = getenv("DESTRIER_PAD_CAPTURE");
    if (given == NULL || given[0] == '\0') {
        return;
    }
    char *copied = strdup(given);
    char *rest = copied;
    char *item;
    while ((item = strsep(&rest, ";")) != NULL) {
        char event[512];
        char kind[32] = "";
        int used = 0;
        if (sscanf(item, "%31s %n", kind, &used) < 1) {
            continue;
        }
        if (strcmp(kind, "connected") == 0) {
            int pad = 0, name_at = 0;
            sscanf(item + used, "%d %n", &pad, &name_at);
            snprintf(event, sizeof event, "pad\nconnected\n%d\n%s", pad, item + used + name_at);
        } else {
            snprintf(event, sizeof event, "pad\n%s\n%s", kind, item + used);
            for (char *at = event + 5 + strlen(kind); *at != '\0'; at++) {
                if (*at == ' ') {
                    *at = '\n';
                }
            }
        }
        graphics_send(event);
    }
    free(copied);
}

// ----- File dialogs (`open_files`, `save_file`) -------------------------------------
//
// SDL's dialogs: the portal's or GTK's (zenity) on Linux, the system's on
// macOS and Windows. The answer comes later, maybe from another thread, as an
// "opened_files number" event with a line per file read (see
// graphics_file_line), or "saved_file number 0/1". With DESTRIER_OPEN_DIALOG
// or DESTRIER_SAVE_DIALOG set, they answer instead (tests): the paths chosen
// to open ("path;path..."), the path to save to; unset or empty, cancelled.

typedef struct GraphicsDialog {
    long long number;
    bool saving;
    // What to save (a copy: the answer may come on another thread).
    char *bytes;
    size_t length;
} GraphicsDialog;

// The answer to an open dialog from its paths (NULL or none: cancelled).
static char *graphics_opened_event(long long number, const char *const *files) {
    size_t length = 0;
    char *event = malloc(64);
    length = (size_t)snprintf(event, 64, "opened_files\n%lld\n", number);
    bool first = true;
    for (size_t index = 0; files != NULL && files[index] != NULL; index++) {
        char *line = graphics_file_line(files[index]);
        if (line == NULL) {
            continue;
        }
        size_t line_length = strlen(line);
        event = realloc(event, length + line_length + 2);
        if (!first) {
            event[length++] = '\n';
        }
        memcpy(event + length, line, line_length);
        length += line_length;
        event[length] = '\0';
        first = false;
        free(line);
    }
    return event;
}

// Writes the dialog's bytes to `path`, whole or not at all; gives whether
// it did.
static bool graphics_save_bytes(const GraphicsDialog *dialog, const char *path) {
    char temporary[PATH_MAX];
    snprintf(temporary, sizeof temporary, "%s.saving", path);
    FILE *file = fopen(temporary, "wb");
    if (file == NULL) {
        return false;
    }
    bool written = fwrite(dialog->bytes, 1, dialog->length, file) == dialog->length;
    written = fclose(file) == 0 && written;
#ifdef DESTRIER_WINDOWS
    // rename does not replace a file on Windows.
    if (written) {
        unlink(path);
    }
#endif
    if (!written || rename(temporary, path) != 0) {
        unlink(temporary);
        return false;
    }
    return true;
}

static char *graphics_dialog_event(GraphicsDialog *dialog, const char *const *files) {
    if (!dialog->saving) {
        return graphics_opened_event(dialog->number, files);
    }
    bool saved = files != NULL && files[0] != NULL && graphics_save_bytes(dialog, files[0]);
    char *event = malloc(64);
    snprintf(event, 64, "saved_file\n%lld\n%d", dialog->number, saved ? 1 : 0);
    return event;
}

static void graphics_dialog_done(void *data, const char *const *files, int filter) {
    (void)filter;
    GraphicsDialog *dialog = data;
    char *event = graphics_dialog_event(dialog, files);
    free(dialog->bytes);
    free(dialog);
    graphics_answer_later(event);
}

// Shows a dialog: to open files (`kinds`, extensions by ","; `many`), or
// to save `bytes` (as `name`).
static void graphics_dialog(long long number, bool saving, const char *given, size_t given_length,
                            const char *value, size_t value_length) {
    GraphicsDialog *dialog = malloc(sizeof(GraphicsDialog));
    dialog->number = number;
    dialog->saving = saving;
    dialog->bytes = NULL;
    dialog->length = 0;
    char *text = strndup(given, given_length);
    bool many = false;
    if (saving) {
        String *encoded = destrier_string_new(value, (int64_t)value_length);
        String *bytes = destrier_bytes_from_base64(encoded);
        destrier_release(encoded);
        if (bytes != NULL) {
            dialog->length = (size_t)bytes->length;
            dialog->bytes = malloc(dialog->length + 1);
            memcpy(dialog->bytes, bytes->bytes, dialog->length);
            destrier_release(bytes);
        }
    } else {
        many = value_length > 0 && value[0] == '1';
    }
    const char *opens = getenv("DESTRIER_OPEN_DIALOG");
    const char *saves = getenv("DESTRIER_SAVE_DIALOG");
    const char *answers = opens == NULL && saves == NULL ? NULL : saving ? saves : opens;
    bool tested = opens != NULL || saves != NULL;
    bool can = !graphics_phone && graphics_window != NULL && sdl.ShowOpenFileDialog != NULL &&
               sdl.ShowSaveFileDialog != NULL;
    if (tested || !can) {
        // Tests, and where there is no dialog: answered at once.
        char *copied = strdup(answers != NULL ? answers : "");
        const char *files[64];
        size_t count = 0;
        char *rest = copied;
        char *path;
        while (rest != NULL && count < 63 && (path = strsep(&rest, ";")) != NULL) {
            if (path[0] != '\0') {
                files[count++] = path;
            }
        }
        files[count] = NULL;
        char *event = graphics_dialog_event(dialog, files);
        free(dialog->bytes);
        free(dialog);
        free(copied);
        free(text);
        if (graphics_window_open) {
            graphics_answer_later(event);
        } else {
            graphics_send(event);
            free(event);
        }
        return;
    }
    if (saving) {
        sdl.ShowSaveFileDialog(graphics_dialog_done, dialog, graphics_window, NULL, 0, text);
    } else {
        // One filter of the extensions given ("png;jpg"); none: any file.
        struct {
            const char *name, *pattern;
        } filter = {"Files", text};
        for (char *at = text; *at != '\0'; at++) {
            if (*at == ',') {
                *at = ';';
            }
        }
        sdl.ShowOpenFileDialog(graphics_dialog_done, dialog, graphics_window,
                               text[0] != '\0' ? &filter : NULL, text[0] != '\0' ? 1 : 0, NULL,
                               many);
    }
    // SDL copies the filters and the start before the dialog returns.
    free(text);
}

// ----- Websockets (`open_socket`) ----------------------------------------------------
//
// An app's sockets go through the runtime's websocket client
// (websocket.c), by the URL the app named them with. What each tells comes
// to the loop as events: "socket number", then "opened" and the protocol,
// "text" and the text, "bytes" and base64, or "closed", the code and the
// reason.

#ifdef DESTRIER_WEBSOCKET
typedef struct {
    long long number;
    // Replaced by a socket opened at the same URL: tells nothing more.
    bool quiet;
} GraphicsSocketTicket;

typedef struct {
    char *url;
    int64_t socket;
    GraphicsSocketTicket *ticket;
} GraphicsSocket;

static pthread_mutex_t graphics_sockets_lock = PTHREAD_MUTEX_INITIALIZER;
static GraphicsSocket *graphics_sockets = NULL;
static size_t graphics_socket_count = 0;

// Forgets the entry at `index` (the lock held).
static void graphics_socket_forget(size_t index) {
    free(graphics_sockets[index].url);
    graphics_sockets[index] = graphics_sockets[--graphics_socket_count];
}

static void graphics_socket_heard(void *data, int kind, int code, const char *bytes,
                                  size_t length) {
    GraphicsSocketTicket *ticket = data;
    pthread_mutex_lock(&graphics_sockets_lock);
    bool quiet = ticket->quiet;
    if (kind == WS_CLOSED) {
        for (size_t index = 0; index < graphics_socket_count; index++) {
            if (graphics_sockets[index].ticket == ticket) {
                graphics_socket_forget(index);
                break;
            }
        }
    }
    pthread_mutex_unlock(&graphics_sockets_lock);
    if (!quiet) {
        WsBytes event = {0};
        char head[96];
        const char *names[] = {"opened", "text", "bytes", "closed"};
        if (kind == WS_CLOSED) {
            snprintf(head, sizeof head, "socket\n%lld\nclosed\n%d\n", ticket->number, code);
        } else {
            snprintf(head, sizeof head, "socket\n%lld\n%s\n", ticket->number, names[kind]);
        }
        ws_add_c(&event, head);
        if (kind == WS_BINARY) {
            ws_base64(&event, (const unsigned char *)bytes, length);
        } else if (kind != WS_CLOSED || ws_utf8((const unsigned char *)bytes, length)) {
            ws_add(&event, bytes, length);
        }
        graphics_answer_later(event.bytes);
    }
    if (kind == WS_CLOSED) {
        free(ticket);
    }
}

typedef struct {
    int64_t socket;
    int code;
    char *reason;
} GraphicsSocketClose;

static void *graphics_socket_close_thread(void *argument) {
    GraphicsSocketClose *closing = argument;
    ws_close(closing->socket, closing->code, closing->reason, true);
    free(closing->reason);
    free(closing);
    return NULL;
}

// Closes a socket beside the loop (closing waits for the server's answer).
static void graphics_socket_close(int64_t socket, int code, const char *reason) {
    GraphicsSocketClose *closing = malloc(sizeof(GraphicsSocketClose));
    closing->socket = socket;
    closing->code = code >= 1000 && code <= 4999 ? code : 1000;
    closing->reason = strdup(reason);
    pthread_t thread;
    if (pthread_create(&thread, NULL, graphics_socket_close_thread, closing) == 0) {
        pthread_detach(thread);
    } else {
        graphics_socket_close_thread(closing);
    }
}

// The socket opened at `url`, or 0 (the lock held).
static int64_t graphics_socket_at(const char *url, size_t length, size_t *index) {
    for (size_t at = 0; at < graphics_socket_count; at++) {
        if (strlen(graphics_sockets[at].url) == length &&
            memcmp(graphics_sockets[at].url, url, length) == 0) {
            *index = at;
            return graphics_sockets[at].socket;
        }
    }
    return 0;
}

static void graphics_socket_open(long long number, const char *url, size_t url_length,
                                 const char *protocols, size_t protocols_length) {
    char *address = strndup(url, url_length);
    WsBytes headers = {0};
    ws_add(&headers, "", 0);
    if (protocols_length > 0) {
        ws_add_c(&headers, "Sec-WebSocket-Protocol: ");
        for (size_t at = 0; at < protocols_length; at++) {
            if (protocols[at] == '\n') {
                ws_add_c(&headers, ", ");
            } else {
                ws_add(&headers, protocols + at, 1);
            }
        }
    }
    GraphicsSocketTicket *ticket = calloc(1, sizeof(GraphicsSocketTicket));
    ticket->number = number;
    int64_t replaced = 0;
    pthread_mutex_lock(&graphics_sockets_lock);
    size_t index = 0;
    replaced = graphics_socket_at(url, url_length, &index);
    if (replaced != 0) {
        graphics_sockets[index].ticket->quiet = true;
        graphics_socket_forget(index);
    }
    // The lock is held while it opens, so that what it tells waits for its
    // entry.
    int64_t socket = ws_open(address, headers.bytes, 30000, graphics_socket_heard, ticket);
    graphics_sockets = realloc(graphics_sockets,
                               sizeof(GraphicsSocket) * (graphics_socket_count + 1));
    graphics_sockets[graphics_socket_count++] = (GraphicsSocket){address, socket, ticket};
    pthread_mutex_unlock(&graphics_sockets_lock);
    free(headers.bytes);
    if (replaced != 0) {
        graphics_socket_close(replaced, 1000, "");
    }
}

static void graphics_socket_send(const char *url, size_t url_length, const char *text,
                                 size_t text_length) {
    pthread_mutex_lock(&graphics_sockets_lock);
    size_t index = 0;
    int64_t socket = graphics_socket_at(url, url_length, &index);
    pthread_mutex_unlock(&graphics_sockets_lock);
    if (socket != 0) {
        char *problem = NULL;
        if (!ws_send(socket, false, text, text_length, &problem)) {
            free(problem);
        }
    }
}

static void graphics_socket_end(const char *url, size_t url_length, const char *value,
                                size_t value_length) {
    pthread_mutex_lock(&graphics_sockets_lock);
    size_t index = 0;
    int64_t socket = graphics_socket_at(url, url_length, &index);
    pthread_mutex_unlock(&graphics_sockets_lock);
    if (socket != 0) {
        // The code, then the reason.
        char *text = strndup(value, value_length);
        char *line = strchr(text, '\n');
        graphics_socket_close(socket, atoi(text), line != NULL ? line + 1 : "");
        free(text);
    }
}

// Off screen (captures, tests): each frame waits for the sockets to tell
// what they have to tell, until none is open (at most 5 seconds), so that
// a capture shows the same thing every run.
static void graphics_capture_sockets(void) {
    int64_t until = ws_now() + 5000;
    for (;;) {
        graphics_send_answers();
        pthread_mutex_lock(&graphics_sockets_lock);
        size_t open = graphics_socket_count;
        pthread_mutex_unlock(&graphics_sockets_lock);
        if (open == 0 || ws_now() >= until) {
            graphics_send_answers();
            return;
        }
        struct timespec pause = {0, 5 * 1000000};
        nanosleep(&pause, NULL);
    }
}
#endif

// ----- The screen, the pointer and the device's preferences -----------------------

// Whether the app wants an event every frame, once it said so ("frames"); -1
// until then.
static int graphics_asked_frames = -1;

static bool graphics_fill_screen(bool on) {
    return graphics_window != NULL && sdl.SetWindowFullscreen != NULL &&
           sdl.SetWindowFullscreen(graphics_window, on);
}

// The mouse is held (`pointer_lock`): only its movement counts, told as
// moves at the place it had.
static bool graphics_locked = false;
static double graphics_mouse_x = 0, graphics_mouse_y = 0;

static bool graphics_lock_pointer(bool on) {
    if (graphics_window == NULL || graphics_phone || sdl.SetWindowRelativeMouseMode == NULL ||
        !sdl.SetWindowRelativeMouseMode(graphics_window, on)) {
        return false;
    }
    if (graphics_locked != on) {
        graphics_locked = on;
        graphics_answer_later(strdup(on ? "lock_changed\n1" : "lock_changed\n0"));
    }
    return true;
}

// Whether the person asked the system for less motion.
static bool graphics_reduced_motion(void) {
    // (Never for captured frames, which are the same everywhere.)
    if (graphics_captured_time >= 0) {
        return false;
    }
#if defined(DESTRIER_WINDOWS)
    // SPI_GETCLIENTAREAANIMATION.
    BOOL animated = TRUE;
    HMODULE user = LoadLibraryA("user32.dll");
    BOOL(WINAPI * read)(UINT, UINT, void *, UINT) =
        user != NULL ? (void *)GetProcAddress(user, "SystemParametersInfoW") : NULL;
    return read != NULL && read(0x1042, 0, &animated, 0) && !animated;
#elif defined(__APPLE__) && defined(DESTRIER_IOS)
    bool (*read)(void) = (bool (*)(void))dlsym(RTLD_DEFAULT, "UIAccessibilityIsReduceMotionEnabled");
    return read != NULL && read();
#elif defined(__APPLE__)
    void *(*get_class)(const char *) = (void *(*)(const char *))dlsym(RTLD_DEFAULT, "objc_getClass");
    void *(*selector)(const char *) =
        (void *(*)(const char *))dlsym(RTLD_DEFAULT, "sel_registerName");
    void *send = dlsym(RTLD_DEFAULT, "objc_msgSend");
    void *workspaces = get_class != NULL ? get_class("NSWorkspace") : NULL;
    if (workspaces == NULL || selector == NULL || send == NULL) {
        return false;
    }
    void *workspace = ((void *(*)(void *, void *))send)(workspaces, selector("sharedWorkspace"));
    return workspace != NULL &&
           ((bool (*)(void *, void *))send)(workspace,
                                            selector("accessibilityDisplayShouldReduceMotion"));
#elif defined(__ANDROID__)
    // "Remove animations" sets the scale of animations to 0.
    char scale[32] = "";
    FILE *read = popen("settings get global animator_duration_scale 2>/dev/null", "r");
    if (read != NULL) {
        if (fgets(scale, sizeof scale, read) == NULL) {
            scale[0] = '\0';
        }
        pclose(read);
    }
    return scale[0] == '0' && strtod(scale, NULL) == 0.0;
#else
    // GNOME's setting, which GTK's desktops share.
    char enabled[32] = "";
    FILE *read = popen("gsettings get org.gnome.desktop.interface enable-animations 2>/dev/null", "r");
    if (read != NULL) {
        if (fgets(enabled, sizeof enabled, read) == NULL) {
            enabled[0] = '\0';
        }
        pclose(read);
    }
    return strncmp(enabled, "false", 5) == 0;
#endif
}

static void graphics_serve(void) {
    while (graphics_requests_length > 0) {
        char *text = graphics_requests_text;
        size_t length = graphics_requests_length;
        graphics_requests_text = NULL;
        graphics_requests_length = 0;
        size_t at = 0;
        while (at < length) {
            char kind[32];
            long long number = 0, key_length = 0, value_length = 0;
            int used = 0;
            if (sscanf(text + at, "%31s %lld %lld %lld\n%n", kind, &number, &key_length,
                       &value_length, &used) != 4 ||
                used <= 0 || key_length < 0 || value_length < 0 ||
                at + (size_t)used + (size_t)key_length + (size_t)value_length > length) {
                break;
            }
            const char *key = text + at + used;
            const char *value = key + key_length;
            at += (size_t)used + (size_t)key_length + (size_t)value_length;
            char path[PATH_MAX];
            graphics_data_path(path, sizeof path, key, key_length);
            if (strcmp(kind, "save") == 0) {
                int problem = graphics_store(key, key_length, value, value_length);
                if (number != 0) {
                    char event[256];
                    if (problem == 0) {
                        snprintf(event, sizeof event, "saved\n%lld\n1", number);
                    } else {
                        snprintf(event, sizeof event, "saved\n%lld\n0\n%s", number, strerror(problem));
                    }
                    graphics_send(event);
                }
            } else if (strcmp(kind, "remove") == 0) {
                unlink(path);
            } else if (strcmp(kind, "after") == 0) {
                graphics_afters = realloc(graphics_afters,
                                          sizeof(GraphicsTimer) * (graphics_after_count + 1));
                graphics_afters[graphics_after_count++] =
                    (GraphicsTimer){number, graphics_now() + strtod(key, NULL)};
            } else if (strcmp(kind, "every") == 0) {
                graphics_set_periods(key, (size_t)key_length);
            } else if (strcmp(kind, "clock") == 0) {
                struct timespec now;
                clock_gettime(CLOCK_REALTIME, &now);
                char event[96];
                snprintf(event, sizeof event, "clock\n%lld\n%lld", number,
                         (long long)now.tv_sec * 1000000000LL + (long long)now.tv_nsec);
                graphics_send(event);
            } else if (strcmp(kind, "fetch") == 0) {
                graphics_fetch(number, key, (size_t)key_length, value, (size_t)value_length,
                               false);
            } else if (strcmp(kind, "download") == 0) {
                graphics_fetch(number, key, (size_t)key_length, value, (size_t)value_length, true);
#ifdef DESTRIER_WEBSOCKET
            } else if (strcmp(kind, "socket_open") == 0) {
                graphics_socket_open(number, key, (size_t)key_length, value,
                                     (size_t)value_length);
            } else if (strcmp(kind, "socket_send") == 0) {
                graphics_socket_send(key, (size_t)key_length, value, (size_t)value_length);
            } else if (strcmp(kind, "socket_close") == 0) {
                graphics_socket_end(key, (size_t)key_length, value, (size_t)value_length);
#endif
            } else if (strcmp(kind, "play") == 0 || strcmp(kind, "pause") == 0 ||
                       strcmp(kind, "seek") == 0 || strcmp(kind, "stop") == 0) {
                // The player as the key, the seconds as the value.
                char seconds[64] = "";
                snprintf(seconds, sizeof seconds, "%.*s", (int)value_length, value);
                graphics_media_command(kind, key, (size_t)key_length, strtod(seconds, NULL));
            } else if (strcmp(kind, "text_area") == 0) {
                // "x y width height cursor": where the input methods'
                // windows go (by the text being typed).
                double area[5] = {0};
                if (sscanf(key, "%lf %lf %lf %lf %lf", &area[0], &area[1], &area[2], &area[3],
                           &area[4]) == 5 &&
                    graphics_window != NULL && graphics_phone) {
                    // On a phone the keyboard shows only while a text field
                    // has the focus (an empty area: none has).
                    if (area[2] > 0 && area[3] > 0) {
                        sdl.StartTextInput(graphics_window);
                    } else if (sdl.StopTextInput != NULL) {
                        sdl.StopTextInput(graphics_window);
                    }
                }
                if (area[2] > 0 && area[3] > 0 &&
                    graphics_window != NULL && sdl.SetTextInputArea != NULL) {
                    double scale = graphics_window_scale(graphics_window);
                    int rect[4] = {(int)(area[0] * scale), (int)(area[1] * scale),
                                   (int)(area[2] * scale), (int)(area[3] * scale)};
                    sdl.SetTextInputArea(graphics_window, rect, (int)(area[4] * scale));
                }
            } else if (strcmp(kind, "open_files") == 0 || strcmp(kind, "save_file") == 0) {
                graphics_dialog(number, strcmp(kind, "save_file") == 0, key, (size_t)key_length,
                                value, (size_t)value_length);
            } else if (strcmp(kind, "open") == 0) {
                graphics_open_url(key, (size_t)key_length);
            } else if (strcmp(kind, "access") == 0) {
                graphics_access_tell(key, (size_t)key_length);
            } else if (strcmp(kind, "icon") == 0) {
                graphics_window_icon(key, (size_t)key_length);
            } else if (strcmp(kind, "rumble") == 0) {
                char asked[96];
                snprintf(asked, sizeof asked, "%.*s", (int)(key_length < 95 ? key_length : 95), key);
                graphics_rumble(asked);
            } else if (strcmp(kind, "copy") == 0) {
                bool copied = graphics_copy(key, (size_t)key_length);
                if (number != 0) {
                    char event[64];
                    snprintf(event, sizeof event, "copied\n%lld\n%d", number, copied ? 1 : 0);
                    graphics_send(event);
                }
            } else if (strcmp(kind, "paste") == 0) {
                char *pasted = graphics_pasted();
                char *event = malloc(strlen(pasted) + 64);
                sprintf(event, "pasted\n%lld\n%s", number, pasted);
                free(pasted);
                graphics_send(event);
                free(event);
            } else if (strcmp(kind, "notify") == 0) {
                // The id as the key; "nanoseconds\ntitle\nbody" as the value.
                const char *title = memchr(value, '\n', (size_t)value_length);
                const char *body =
                    title != NULL ? memchr(title + 1, '\n', (size_t)(value + value_length - title - 1))
                                  : NULL;
                if (title != NULL && body != NULL) {
                    graphics_notify(key, (size_t)key_length, strtoll(value, NULL, 10), title + 1,
                                    (size_t)(body - title - 1), body + 1,
                                    (size_t)(value + value_length - body - 1));
                }
            } else if (strcmp(kind, "unnotify") == 0) {
                graphics_unnotify(key, (size_t)key_length);
            } else if (strcmp(kind, "haptic") == 0) {
                graphics_haptic(key, (size_t)key_length);
            } else if (strcmp(kind, "share_file") == 0) {
                graphics_share_file(key, (size_t)key_length, value, (size_t)value_length);
            } else if (strcmp(kind, "share") == 0) {
                const char *done =
                    graphics_share(key, (size_t)key_length, value, (size_t)value_length);
                if (number != 0) {
                    char event[64];
                    snprintf(event, sizeof event, "shared\n%lld\n%s", number, done);
                    graphics_send(event);
                }
            } else if (strcmp(kind, "share_files") == 0) {
#if defined(__ANDROID__) || defined(DESTRIER_IOS)
                bool takes = true;
#else
                bool takes = getenv("DESTRIER_PHONE_CAPTURE") != NULL;
#endif
                char event[64];
                snprintf(event, sizeof event, "share_files\n%lld\n%d", number, takes ? 1 : 0);
                graphics_send(event);
            } else if (strcmp(kind, "save_secret") == 0) {
                graphics_save_secret(key, (size_t)key_length, value, (size_t)value_length);
            } else if (strcmp(kind, "remove_secret") == 0) {
                graphics_remove_secret(key, (size_t)key_length);
            } else if (strcmp(kind, "position") == 0) {
                graphics_position(number, key_length > 0 && key[0] == '1');
            } else if (strcmp(kind, "photo") == 0) {
                graphics_photo(number, key_length > 0 && key[0] == 'c');
            } else if (strcmp(kind, "record") == 0) {
                graphics_record(number);
            } else if (strcmp(kind, "stop_recording") == 0) {
                graphics_stop_recording();
            } else if (strcmp(kind, "load_secret") == 0) {
                size_t found_length = 0;
                char *found = graphics_load_secret(key, (size_t)key_length, &found_length);
                char *event = malloc(found_length + 64);
                int head = snprintf(event, 64, "loaded\n%lld\n%d\n", number, found != NULL ? 1 : 0);
                if (found != NULL) {
                    memcpy(event + head, found, found_length);
                }
                event[head + (int)found_length] = '\0';
                free(found);
                graphics_send(event);
                free(event);
            } else if (strcmp(kind, "ask_push") == 0) {
                graphics_push(number);
            } else if (strcmp(kind, "notifications") == 0 ||
                       strcmp(kind, "ask_notifications") == 0) {
                graphics_notifications(number, strcmp(kind, "ask_notifications") == 0);
            } else if (strcmp(kind, "quit") == 0) {
                graphics_asked_quit = true;
            } else if (strcmp(kind, "menu_bar") == 0) {
                graphics_menu_bar(key, (size_t)key_length);
            } else if (strcmp(kind, "title") == 0) {
                free(graphics_asked_title);
                graphics_asked_title = strndup(key, (size_t)key_length);
            } else if (strcmp(kind, "work") == 0) {
                graphics_work_start(number);
            } else if (strcmp(kind, "frames") == 0) {
                graphics_asked_frames = key[0] == '1';
            } else if (strcmp(kind, "fullscreen") == 0 || strcmp(kind, "pointer_lock") == 0) {
                bool did = strcmp(kind, "fullscreen") == 0 ? graphics_fill_screen(key[0] == '1')
                                                           : graphics_lock_pointer(key[0] == '1');
                char event[64];
                snprintf(event, sizeof event, "%s\n%lld\n%d", kind, number, did ? 1 : 0);
                graphics_send(event);
            } else if (strcmp(kind, "preferences") == 0) {
                char event[64];
                snprintf(event, sizeof event, "preferences\n%lld\n%d\n%d", number,
                         graphics_phone ? 1 : 0, graphics_reduced_motion() ? 1 : 0);
                graphics_send(event);
            } else if (strcmp(kind, "persist") == 0 || strcmp(kind, "persisted") == 0) {
                // Saved data is files of the app's data folder: kept already.
                char event[64];
                snprintf(event, sizeof event, "persisted\n%lld\n1", number);
                graphics_send(event);
            } else if (strcmp(kind, "load") == 0) {
                FILE *file = fopen(path, "rb");
                char *event = NULL;
                if (file == NULL) {
                    event = malloc(64);
                    snprintf(event, 64, "loaded\n%lld\n0", number);
                } else {
                    fseek(file, 0, SEEK_END);
                    long size = ftell(file);
                    fseek(file, 0, SEEK_SET);
                    event = malloc((size_t)(size > 0 ? size : 0) + 64);
                    int head = snprintf(event, 64, "loaded\n%lld\n1\n", number);
                    size_t read = size > 0 ? fread(event + head, 1, (size_t)size, file) : 0;
                    event[head + (int)read] = '\0';
                    fclose(file);
                }
                graphics_send(event);
                free(event);
            }
        }
        free(text);
    }
}

// The window's surface, by the system's kind of window.
static WGPUSurface graphics_window_surface(SDLWindow *window) {
    const char *driver = sdl.GetCurrentVideoDriver();
    SDLPropertiesID properties = sdl.GetWindowProperties(window);
    WGPUSurfaceSourceXlibWindow xlib = {.chain = {.sType = WGPUSType_SurfaceSourceXlibWindow}};
    WGPUSurfaceSourceWaylandSurface wayland = {
        .chain = {.sType = WGPUSType_SurfaceSourceWaylandSurface}};
    WGPUSurfaceSourceMetalLayer metal = {.chain = {.sType = WGPUSType_SurfaceSourceMetalLayer}};
    WGPUSurfaceSourceWindowsHWND hwnd = {.chain = {.sType = WGPUSType_SurfaceSourceWindowsHWND}};
    WGPUSurfaceSourceAndroidNativeWindow android = {
        .chain = {.sType = WGPUSType_SurfaceSourceAndroidNativeWindow}};
    WGPUSurfaceDescriptor surface = {.label = graphics_text("destrier")};
    if (driver != NULL && strcmp(driver, "x11") == 0) {
        xlib.display = sdl.GetPointerProperty(properties, "SDL.window.x11.display", NULL);
        xlib.window = (uint64_t)sdl.GetNumberProperty(properties, "SDL.window.x11.window", 0);
        surface.nextInChain = &xlib.chain;
    } else if (driver != NULL && strcmp(driver, "wayland") == 0) {
        wayland.display = sdl.GetPointerProperty(properties, "SDL.window.wayland.display", NULL);
        wayland.surface = sdl.GetPointerProperty(properties, "SDL.window.wayland.surface", NULL);
        surface.nextInChain = &wayland.chain;
    } else if (driver != NULL && strcmp(driver, "windows") == 0) {
        hwnd.hinstance = sdl.GetPointerProperty(properties, "SDL.window.win32.instance", NULL);
        hwnd.hwnd = sdl.GetPointerProperty(properties, "SDL.window.win32.hwnd", NULL);
        surface.nextInChain = &hwnd.chain;
    } else if (driver != NULL && strcmp(driver, "android") == 0) {
        android.window = sdl.GetPointerProperty(properties, "SDL.window.android.window", NULL);
        surface.nextInChain = &android.chain;
    } else if (driver != NULL &&
               (strcmp(driver, "cocoa") == 0 || strcmp(driver, "uikit") == 0) &&
               sdl.Metal_CreateView != NULL) {
        metal.layer = sdl.Metal_GetLayer(sdl.Metal_CreateView(window));
        surface.nextInChain = &metal.chain;
    } else {
        fprintf(stderr, "graphics: cannot draw in a window of `%s`\n",
                driver != NULL ? driver : "this system");
        exit(1);
    }
    return wgpu.InstanceCreateSurface(gpu.instance, &surface);
}

// Makes the surface of a phone's window again when Android took the last
// one back and gave another, or the app comes back. Whether it did: the
// frame must then be drawn, even if it is as the last one.
static bool graphics_renew_surface(SDLWindow *window) {
    pthread_mutex_lock(&graphics_surface_lock);
    graphics_drop_lost_surface();
    bool renewed = gpu.surface == NULL && graphics_surface_there;
    if (renewed) {
        gpu.surface = graphics_window_surface(window);
    }
    pthread_mutex_unlock(&graphics_surface_lock);
    if (renewed) {
        graphics_size_textures();
    }
    return renewed;
}

// ----- Other windows (`App.windows`) ------------------------------------------------
//
// On the desktop, the app's other windows are windows of their own. The
// draw list starts with their parts (GRAPHICS_WINDOW): after each frame of
// the main window, the windows listed are opened (once, by id), retitled,
// drawn, and those no longer listed closed. Each has its own surface and
// textures, swapped into `gpu` while it is drawn. Their pointer events go to
// the app as "in_window id event", and their close buttons as
// "window_closed id". Captured frames draw them off screen too, each saved
// beside the main one as `<name>-<id>.png`.

#define GRAPHICS_OTHERS 16

typedef struct {
    char id[128];
    char title[256];
    SDLWindow *window;  // NULL off screen
    uint32_t number;    // SDL's id of the window
    WGPUSurface surface;
    WGPUTexture color, depth, target;
    uint32_t pixel_width, pixel_height;
    // (As `gpu` has them; its frames always have all their pixels.)
    uint32_t small_width, small_height;
    double share;
    WGPUTexture small;
    double width, height;  // in logical pixels
    int64_t start, length;  // its draw list, in the main one
    bool listed;
} GraphicsOther;

static GraphicsOther graphics_others[GRAPHICS_OTHERS];
static size_t graphics_other_count = 0;

// Puts `other`'s surface, size and textures in `gpu` (and back, called
// again).
static void graphics_other_swap(GraphicsOther *other) {
#define GRAPHICS_SWAP(type, one, two) \
    do {                              \
        type kept = (one);            \
        (one) = (two);                \
        (two) = kept;                 \
    } while (0)
    GRAPHICS_SWAP(WGPUSurface, gpu.surface, other->surface);
    GRAPHICS_SWAP(WGPUTexture, gpu.color, other->color);
    GRAPHICS_SWAP(WGPUTexture, gpu.depth, other->depth);
    GRAPHICS_SWAP(WGPUTexture, gpu.target, other->target);
    GRAPHICS_SWAP(uint32_t, gpu.width, other->pixel_width);
    GRAPHICS_SWAP(uint32_t, gpu.height, other->pixel_height);
    GRAPHICS_SWAP(uint32_t, gpu.small_width, other->small_width);
    GRAPHICS_SWAP(uint32_t, gpu.small_height, other->small_height);
    GRAPHICS_SWAP(double, gpu.share, other->share);
    GRAPHICS_SWAP(WGPUTexture, gpu.small, other->small);
#undef GRAPHICS_SWAP
}

// The other window of SDL's id `number`, or NULL (the main window's).
static GraphicsOther *graphics_other_of(uint32_t number) {
    for (size_t index = 0; index < graphics_other_count; index++) {
        if (graphics_others[index].window != NULL && graphics_others[index].number == number) {
            return &graphics_others[index];
        }
    }
    return NULL;
}

static void graphics_other_close(GraphicsOther *other) {
    WGPUTexture textures[] = {other->color, other->depth, other->target};
    for (size_t index = 0; index < 3; index++) {
        if (textures[index] != NULL) {
            wgpu.TextureRelease(textures[index]);
        }
    }
    if (other->surface != NULL) {
        wgpu.SurfaceRelease(other->surface);
    }
    if (other->window != NULL) {
        sdl.DestroyWindow(other->window);
    }
    memset(other, 0, sizeof *other);
}

// The size of `other`'s window again, its textures made for it.
static void graphics_other_sized(GraphicsOther *other) {
    if (other->window != NULL) {
        int pixel_width = 0, pixel_height = 0, width = 0, height = 0;
        sdl.GetWindowSizeInPixels(other->window, &pixel_width, &pixel_height);
        graphics_window_size(other->window, &width, &height);
        other->pixel_width = (uint32_t)(pixel_width > 0 ? pixel_width : 0);
        other->pixel_height = (uint32_t)(pixel_height > 0 ? pixel_height : 0);
        other->width = width;
        other->height = height;
    }
    if (other->pixel_width == 0 || other->pixel_height == 0) {
        return;
    }
    graphics_other_swap(other);
    graphics_size_textures();
    graphics_other_swap(other);
}

// Reads a text of the draw list (a count, then its bytes) into `out`.
static bool graphics_list_text(const double *list, int64_t length, int64_t *at, char *out,
                               size_t room) {
    if (*at >= length) {
        return false;
    }
    int64_t count = (int64_t)list[*at];
    if (count < 0 || *at + 1 + count > length) {
        return false;
    }
    size_t kept = 0;
    for (int64_t index = 0; index < count; index++) {
        if (kept + 1 < room) {
            out[kept++] = (char)(int)list[*at + 1 + index];
        }
    }
    out[kept] = '\0';
    *at += 1 + count;
    return true;
}

// Opens, retitles and closes the other windows as the last draw list
// lists them; `on_screen` false for captured frames.
static void graphics_others_follow(bool on_screen) {
    for (size_t index = 0; index < graphics_other_count; index++) {
        graphics_others[index].listed = false;
    }
    const double *list = graphics_list != NULL ? (const double *)graphics_list->data : NULL;
    int64_t length = graphics_list != NULL ? graphics_list->length : 0;
    int64_t at = 0;
    while (list != NULL && at < length && (int)list[at] == GRAPHICS_WINDOW) {
        at++;
        char id[128], title[256];
        if (!graphics_list_text(list, length, &at, id, sizeof id) ||
            !graphics_list_text(list, length, &at, title, sizeof title) || at + 3 > length) {
            break;
        }
        double width = list[at], height = list[at + 1];
        int64_t count = (int64_t)list[at + 2];
        at += 3;
        if (count < 0 || at + count > length) {
            break;
        }
        GraphicsOther *other = NULL;
        for (size_t index = 0; index < graphics_other_count; index++) {
            if (strcmp(graphics_others[index].id, id) == 0) {
                other = &graphics_others[index];
            }
        }
        if (other == NULL && graphics_other_count < GRAPHICS_OTHERS) {
            other = &graphics_others[graphics_other_count++];
            memset(other, 0, sizeof *other);
            snprintf(other->id, sizeof other->id, "%s", id);
            snprintf(other->title, sizeof other->title, "%s", title);
            int across = width >= 1 ? (int)width : 1, down = height >= 1 ? (int)height : 1;
            if (on_screen) {
                other->window = sdl.CreateWindow(
                    title, across, down, SDL_WINDOW_RESIZABLE_FLAG | SDL_WINDOW_HIGH_PIXEL_DENSITY_FLAG);
                if (other->window == NULL) {
                    fprintf(stderr, "graphics: cannot open the window `%s`: %s\n", id,
                            sdl.GetError());
                    graphics_other_count--;
                    other = NULL;
                } else {
                    if (!graphics_phone) {
                        sdl.StartTextInput(other->window);
                    }
                    other->number = sdl.GetWindowID != NULL ? sdl.GetWindowID(other->window) : 0;
                    other->surface = graphics_window_surface(other->window);
                }
            } else {
                other->pixel_width = (uint32_t)across;
                other->pixel_height = (uint32_t)down;
                other->width = across;
                other->height = down;
            }
            if (other != NULL) {
                graphics_other_sized(other);
            }
        }
        if (other != NULL) {
            other->listed = true;
            other->start = at;
            other->length = count;
            if (strcmp(other->title, title) != 0) {
                snprintf(other->title, sizeof other->title, "%s", title);
                if (other->window != NULL) {
                    sdl.SetWindowTitle(other->window, title);
                }
            }
        }
        at += count;
    }
    size_t kept = 0;
    for (size_t index = 0; index < graphics_other_count; index++) {
        if (graphics_others[index].listed) {
            graphics_others[kept++] = graphics_others[index];
        } else {
            graphics_other_close(&graphics_others[index]);
        }
    }
    graphics_other_count = kept;
}

// Encodes `other`'s part of the last draw list as the frame to draw.
static bool graphics_other_encode(GraphicsOther *other) {
    if (graphics_list == NULL ||
        other->start + other->length > (int64_t)graphics_list->length) {
        return false;
    }
    graphics_density = other->width > 0 ? other->pixel_width / other->width : 1.0;
    graphics_encode(&graphics_frame, (const double *)graphics_list->data + other->start,
                    other->length, other->width > 0 ? other->width : 1.0,
                    other->height > 0 ? other->height : 1.0);
    if (graphics_frame.problem != NULL) {
        fprintf(stderr, "graphics: %s\n", graphics_frame.problem);
        return false;
    }
    return true;
}

// Draws the other windows (after the main one, whose frame this replaces).
static void graphics_others_draw(void) {
    bool canvas = graphics_canvas.on;
    graphics_canvas.on = false;
    for (size_t index = 0; index < graphics_other_count; index++) {
        GraphicsOther *other = &graphics_others[index];
        if (other->surface == NULL || other->pixel_width == 0 || other->pixel_height == 0 ||
            !graphics_other_encode(other)) {
            continue;
        }
        graphics_other_swap(other);
        WGPUSurfaceTexture next = {0};
        wgpu.SurfaceGetCurrentTexture(gpu.surface, &next);
        if (next.status == WGPUSurfaceGetCurrentTextureStatus_SuccessOptimal ||
            next.status == WGPUSurfaceGetCurrentTextureStatus_SuccessSuboptimal) {
            WGPUTextureView view = wgpu.TextureCreateView(next.texture, NULL);
            graphics_draw(view);
            wgpu.SurfacePresent(gpu.surface);
            wgpu.TextureViewRelease(view);
        } else {
            graphics_size_textures();
        }
        if (next.texture != NULL) {
            wgpu.TextureRelease(next.texture);
        }
        graphics_other_swap(other);
    }
    graphics_canvas.on = canvas;
}

// Saves each other window's frame beside the main one's, captured at
// `path` (`<name>-<id>.png`).
static void graphics_capture(const char *path);
static void graphics_others_capture(const char *path) {
    graphics_others_follow(false);
    bool canvas = graphics_canvas.on;
    graphics_canvas.on = false;
    size_t stem = strlen(path);
    if (stem >= 4 && strcmp(path + stem - 4, ".png") == 0) {
        stem -= 4;
    }
    for (size_t index = 0; index < graphics_other_count; index++) {
        GraphicsOther *other = &graphics_others[index];
        if (!graphics_other_encode(other)) {
            exit(1);
        }
        char *named = malloc(stem + strlen(other->id) + 8);
        sprintf(named, "%.*s-%s.png", (int)stem, path, other->id);
        graphics_other_swap(other);
        graphics_capture(named);
        graphics_other_swap(other);
        free(named);
    }
    graphics_canvas.on = canvas;
}

static void graphics_others_close(void) {
    for (size_t index = 0; index < graphics_other_count; index++) {
        graphics_other_close(&graphics_others[index]);
    }
    graphics_other_count = 0;
}


static void graphics_run_here(String *text, Closure *handler, Adapter1 adapter);

#ifdef __APPLE__
// On macOS and iOS the window is the main thread's (runtime.c).
typedef struct {
    String *text;
    Closure *handler;
    Adapter1 adapter;
} GraphicsRunJob;

void destrier_on_main_thread(void (*job)(void *), void *data);

static void graphics_run_job(void *data) {
    GraphicsRunJob *job = data;
    graphics_run_here(job->text, job->handler, job->adapter);
}
#endif

void destrier_graphics_run(String *text, Closure *handler, Adapter1 adapter) {
#ifdef __APPLE__
    // Captured frames need no window: they stay on the script's thread.
    if (getenv("DESTRIER_GRAPHICS_CAPTURE") == NULL) {
        GraphicsRunJob job = {text, handler, adapter};
        destrier_on_main_thread(graphics_run_job, &job);
        return;
    }
#endif
    graphics_run_here(text, handler, adapter);
}

// The fingers on the screen, by the system's number: told as 2, 3... (the
// mouse is 1).
static uint64_t graphics_fingers[16];
static double graphics_finger_places[16][2];

static void graphics_pointer_text(char *event, size_t room, const char *kind, double x, double y,
                                  int button, int id, const char *what, double across,
                                  double down) {
    snprintf(event, room, "%s\n%.9g\n%.9g\n%d\n%d\n%s\n%.9g\n%.9g", kind, x, y, button, id, what,
             across, down);
}

// A finger's event as a pointer's, in a window of `width` by `height`.
// (Nothing for a touchpad's fingers, nor for a mouse's played as one.)
static void graphics_finger_event(const SDLEvent *happened, double width, double height,
                                  char *event, size_t room) {
    if (sdl.GetTouchDeviceType == NULL || happened->finger.touch == ~0ull ||
        sdl.GetTouchDeviceType(happened->finger.touch) != 0) {
        return;
    }
    bool down = happened->type == SDL_EVENT_FINGER_DOWN_TYPE;
    bool moving = happened->type == SDL_EVENT_FINGER_MOTION_TYPE;
    uint64_t finger = happened->finger.finger + 1;
    int slot = -1;
    for (int index = 15; index >= 0; index--) {
        if (graphics_fingers[index] == finger) {
            slot = index;
            break;
        }
        if (down && graphics_fingers[index] == 0) {
            slot = index;
        }
    }
    if (slot < 0) {
        return;
    }
    double x = happened->finger.x * width, y = happened->finger.y * height;
    double *last = graphics_finger_places[slot];
    double across = down ? 0.0 : x - last[0], along = down ? 0.0 : y - last[1];
    last[0] = x;
    last[1] = y;
    graphics_fingers[slot] = down || moving ? finger : 0;
    graphics_pointer_text(event, room,
                          down ? "pointer_down" : moving ? "pointer_move" : "pointer_up", x, y,
                          moving ? 0 : 1, slot + 2, "touch", moving ? across : 0.0,
                          moving ? along : 0.0);
}

// What a mouse event comes from: a finger's are told as the finger's own
// when they can be.
static const char *graphics_mouse_kind(uint32_t which) {
    return which == 0xFFFFFFFFu ? "touch" : which == 0xFFFFFFFEu ? "pen" : "mouse";
}

static bool graphics_finger_mouse(uint32_t which) {
    return which == 0xFFFFFFFFu && sdl.GetTouchDeviceType != NULL;
}

static void graphics_run_here(String *text, Closure *handler, Adapter1 adapter) {
    GraphicsSettings settings = graphics_settings_read(text);
    graphics_find_data_folder(settings.title);
    snprintf(graphics_notice_app, sizeof graphics_notice_app, "%s", settings.title);
    destrier_graphics_next(handler, adapter);
    const char *capture = getenv("DESTRIER_GRAPHICS_CAPTURE");
    graphics_load_wgpu();
    if (wgpu.problem != NULL) {
        graphics_fail(wgpu.problem);
    }
    char event[512];
    // (Not with a canvas of fixed size: that has its own pixels.)
    double ratio = graphics_canvas.on ? 0.0 : settings.ratio;
    gpu.instance = wgpu.CreateInstance(NULL);
    if (capture != NULL && capture[0] != '\0') {
        // Off screen: the size as given, one pixel per logical pixel.
        gpu.format = WGPUTextureFormat_RGBA8Unorm;
        gpu.width = (uint32_t)settings.width;
        gpu.height = (uint32_t)settings.height;
        graphics_start_gpu();
        graphics_start_pipelines();
        graphics_size_window(ratio);
        graphics_captured_time = 0;
        // The other windows are windows of their own (drawn off screen).
        snprintf(event, sizeof event, "start\n%d\n%d\n0\n0\n0\n0\n1", settings.width,
                 settings.height);
        graphics_send(event);
        graphics_pad_capture();
        // DESTRIER_DROP_CAPTURE: "x;y;path;path...", files dropped as the
        // app starts (tests).
        const char *dropping = getenv("DESTRIER_DROP_CAPTURE");
        if (dropping != NULL && dropping[0] != '\0') {
            char *copied = strdup(dropping);
            char *rest = copied;
            double drop_x = strtod(strsep(&rest, ";"), NULL);
            double drop_y = rest != NULL ? strtod(strsep(&rest, ";"), NULL) : 0;
            char *path;
            while (rest != NULL && (path = strsep(&rest, ";")) != NULL) {
                if (path[0] != '\0') {
                    graphics_drop_add(path);
                }
            }
            graphics_drop_send(drop_x, drop_y);
            free(copied);
        }
        const char *count = getenv("DESTRIER_GRAPHICS_FRAMES");
        int frames = count != NULL ? atoi(count) : 0;
        for (int index = 0; index < frames && !graphics_asked_quit; index++) {
            if (graphics_asked_frames >= 0) {
                settings.frames = graphics_asked_frames;
            }
            // Time moves on a frame at a time, and timers come when due.
            // (The frame before is encoded, as a window does: shapes are kept
            // from the second one on.)
            graphics_encode_last(settings.width, settings.height, false);
            graphics_timed(graphics_captured_time, 0);
            graphics_captured_time = (index + 1) * 1000.0 / 60.0;
            graphics_fire_timers();
            graphics_fire_notices();
            graphics_media_tell();
            graphics_access_answer();
#ifdef DESTRIER_WEBSOCKET
            graphics_capture_sockets();
#endif
            if (!settings.frames) {
                continue;
            }
            snprintf(event, sizeof event, "frame\n%.17g\n%d\n%d", 1.0 / 60.0, settings.width,
                     settings.height);
            graphics_send(event);
#ifdef DESTRIER_SOUND_PLAYER
            sound_advance(1.0 / 60.0);
#endif
        }
        graphics_encode_last(settings.width, settings.height, true);
        if (graphics_frame.problem != NULL) {
            exit(1);
        }
        graphics_capture(capture);
        graphics_others_capture(capture);
        graphics_others_close();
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
    uint64_t window_flags = SDL_WINDOW_RESIZABLE_FLAG | SDL_WINDOW_HIGH_PIXEL_DENSITY_FLAG;
#ifdef DESTRIER_WINDOWS
    // Shown once the screen readers' adapter is on it: on Windows it must
    // come before the window is first shown.
    if (sdl.ShowWindow != NULL) {
        window_flags |= 0x8ull; // SDL_WINDOW_HIDDEN
    }
#endif
    SDLWindow *window =
        sdl.CreateWindow(settings.title, settings.width, settings.height, window_flags);
    if (window == NULL) {
        fprintf(stderr, "graphics: cannot open a window: %s\n", sdl.GetError());
        exit(1);
    }
    // Typed text as text events (`on_text`), with the system's input methods;
    // on a phone, once a text field has the focus (it shows the keyboard).
    if (!graphics_phone) {
        sdl.StartTextInput(window);
    }
    graphics_window = window;
    graphics_window_open = true;
    // Gamepads, for an app that wants them: those connected already come
    // as events too.
    if (settings.gamepads && sdl.InitSubSystem != NULL) {
        sdl.InitSubSystem(0x2000u);  // SDL_INIT_GAMEPAD
    }
    SDLPropertiesID properties = sdl.GetWindowProperties(window);
    // Screen readers: on macOS, through the window's own view.
#ifdef DESTRIER_WINDOWS
    graphics_access_start(sdl.GetPointerProperty(properties, "SDL.window.win32.hwnd", NULL));
    if (sdl.ShowWindow != NULL) {
        sdl.ShowWindow(window);
    }
#else
    graphics_access_start(sdl.GetPointerProperty(properties, "SDL.window.cocoa.window", NULL));
#endif
    pthread_mutex_lock(&graphics_surface_lock);
    while (!graphics_surface_there) {
        pthread_cond_wait(&graphics_surface_came, &graphics_surface_lock);
    }
    graphics_surface_lost = false;
    gpu.surface = graphics_window_surface(window);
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
    pthread_mutex_unlock(&graphics_surface_lock);
    graphics_start_pipelines();
    int pixel_width = 0, pixel_height = 0, width = 0, height = 0;
    sdl.GetWindowSizeInPixels(window, &pixel_width, &pixel_height);
    graphics_window_size(window, &width, &height);
    gpu.width = (uint32_t)pixel_width;
    gpu.height = (uint32_t)pixel_height;
    graphics_window_width = width;
    graphics_size_window(ratio);
    char safe[96];
    graphics_safe_text(window, width, height, safe, sizeof safe);
    // On the desktop, the other windows are windows of their own; on a
    // phone, panels the app draws.
    snprintf(event, sizeof event, "start\n%d\n%d%s%s", width, height, safe,
             graphics_phone ? "" : "\n1");
    graphics_send(event);
    // A phone's app is told it goes away in an event watch, before the
    // system may stop it (graphics_watch).
    graphics_loop_thread = pthread_self();
    graphics_hidden = false;
    if (graphics_phone && sdl.AddEventWatch != NULL) {
        sdl.AddEventWatch(graphics_watch, NULL);
    }
#if defined(__ANDROID__) && defined(DESTRIER_ANDROID_APP)
    // Back goes to the app when it has `on_back`.
    if (settings.back) {
        graphics_android_call("setBackWanted", "(Z)V", (jboolean)1);
    }
#endif
    uint64_t last = sdl.GetTicksNS();
    double drop_x = 0, drop_y = 0;
    bool reduced_motion = settings.preferences && graphics_reduced_motion();
    bool running = true;
    bool changed = true;
    // The window must be drawn, even with the frame it shows.
    bool again = true;
    // Whether a phone's app is in the background, where it draws nothing.
    bool away = false;
    // When a frame was last shown, and how long frames take to come: how
    // long an app waits after one that is as the one before.
    uint64_t shown = 0;
    double every = 1e9 / 60.0;
    while (running) {
        SDLEvent happened;
        if (graphics_asked_frames >= 0) {
            settings.frames = graphics_asked_frames;
        }
        // An app without frame events sleeps until something happens.
        bool waiting = !settings.frames && !changed;
        // Without frames, it sleeps until something happens or a timer is
        // due.
        int32_t timer = graphics_timer_wait();
        int32_t notice = graphics_notice_wait();
        if (notice >= 0 && (timer < 0 || notice < timer)) {
            timer = notice;
        }
        while (waiting ? (timer < 0 ? sdl.WaitEvent(&happened)
                                    : sdl.WaitEventTimeout(&happened, timer))
                       : sdl.PollEvent(&happened)) {
            waiting = false;
            graphics_scale_event(window, &happened);
            char key[64];
            event[0] = '\0';
            // Another window's events (`App.windows`).
            // Shown, moved to another screen, back from an icon...
            again = again || (happened.type >= 0x202u && happened.type < 0x300u) ||
                    happened.type == SDL_EVENT_DID_ENTER_FOREGROUND_TYPE;
            // Shown, moved to another screen, back from an icon...
            again = again || (happened.type >= 0x202u && happened.type < 0x300u) ||
                    happened.type == SDL_EVENT_DID_ENTER_FOREGROUND_TYPE;
            GraphicsOther *other = NULL;
            if ((happened.type >= 0x200 && happened.type < 0x300) ||
                (happened.type >= SDL_EVENT_MOUSE_MOTION_TYPE &&
                 happened.type <= SDL_EVENT_MOUSE_WHEEL_TYPE)) {
                // (`window` is at the same place in each of these.)
                other = graphics_other_of(happened.type < 0x300 ? happened.window.window
                                                                : happened.motion.window);
            } else if (happened.type >= SDL_EVENT_FINGER_DOWN_TYPE &&
                       happened.type <= SDL_EVENT_FINGER_CANCELED_TYPE) {
                other = graphics_other_of(happened.finger.window);
            }
            if (other != NULL && happened.type >= 0x200 && happened.type < 0x300) {
                if (happened.type == SDL_EVENT_WINDOW_CLOSE_REQUESTED_TYPE) {
                    snprintf(event, sizeof event, "window_closed\n%s", other->id);
                    graphics_send(event);
                    changed = true;
                } else if (happened.type == SDL_EVENT_WINDOW_RESIZED_TYPE ||
                           happened.type == SDL_EVENT_WINDOW_PIXEL_SIZE_CHANGED_TYPE) {
                    graphics_other_sized(other);
                    changed = true;
                }
                continue;
            }
            switch (happened.type) {
            case SDL_EVENT_QUIT_TYPE:
            case SDL_EVENT_WINDOW_CLOSE_REQUESTED_TYPE:
                // The last moment to save: the app is hidden for good.
                if (!graphics_hidden) {
                    graphics_hide();
                }
                running = false;
                break;
            case SDL_EVENT_DID_ENTER_BACKGROUND_TYPE:
                // The surface goes with the window Android gave: none is
                // drawn on until the app comes back.
                away = true;
                if (graphics_phone && gpu.surface != NULL) {
                    wgpu.SurfaceRelease(gpu.surface);
                    gpu.surface = NULL;
                }
                if (!graphics_hidden) {
                    graphics_hide();
                    changed = true;
                }
                break;
            case SDL_EVENT_DID_ENTER_FOREGROUND_TYPE:
                away = false;
                if (graphics_hidden) {
                    graphics_hidden = false;
                    snprintf(event, sizeof event, "shown");
                    last = sdl.GetTicksNS();
#ifdef DESTRIER_SOUND_PLAYER
                    sound_pause(false);
#endif
                }
                break;
            case SDL_EVENT_WINDOW_MINIMIZED_TYPE:
                if (!graphics_hidden) {
                    graphics_hide();
                    changed = true;
                }
                break;
            case SDL_EVENT_WINDOW_RESTORED_TYPE:
                if (graphics_hidden) {
                    graphics_hidden = false;
                    snprintf(event, sizeof event, "shown");
                    // The next frame's seconds start now, not when it was
                    // hidden.
                    last = sdl.GetTicksNS();
#ifdef DESTRIER_SOUND_PLAYER
                    sound_pause(false);
#endif
                }
                break;
            case SDL_EVENT_WINDOW_FOCUS_GAINED_TYPE:
            case SDL_EVENT_WINDOW_FOCUS_LOST_TYPE:
                if (graphics_reader.running) {
                    graphics_reader.focus(happened.type == SDL_EVENT_WINDOW_FOCUS_GAINED_TYPE);
                }
                // The person may have changed the system's settings meanwhile.
                if (settings.preferences && happened.type == SDL_EVENT_WINDOW_FOCUS_GAINED_TYPE) {
                    bool reduced = graphics_reduced_motion();
                    if (reduced != reduced_motion) {
                        reduced_motion = reduced;
                        snprintf(event, sizeof event, "preferences_changed\n%d\n%d",
                                 graphics_phone ? 1 : 0, reduced ? 1 : 0);
                    }
                }
                break;
            case SDL_EVENT_WINDOW_ENTER_FULLSCREEN_TYPE:
            case SDL_EVENT_WINDOW_LEAVE_FULLSCREEN_TYPE:
                snprintf(event, sizeof event, "fullscreen_changed\n%d",
                         happened.type == SDL_EVENT_WINDOW_ENTER_FULLSCREEN_TYPE ? 1 : 0);
                break;
            case SDL_EVENT_WINDOW_RESIZED_TYPE:
            case SDL_EVENT_WINDOW_PIXEL_SIZE_CHANGED_TYPE:
            case SDL_EVENT_WINDOW_SAFE_AREA_CHANGED_TYPE:
                sdl.GetWindowSizeInPixels(window, &pixel_width, &pixel_height);
                graphics_window_size(window, &width, &height);
                if ((uint32_t)pixel_width != gpu.width || (uint32_t)pixel_height != gpu.height ||
                    happened.type == SDL_EVENT_WINDOW_SAFE_AREA_CHANGED_TYPE) {
                    bool sized =
                        (uint32_t)pixel_width != gpu.width || (uint32_t)pixel_height != gpu.height;
                    gpu.width = (uint32_t)pixel_width;
                    gpu.height = (uint32_t)pixel_height;
                    graphics_window_width = width;
                    if (sized && gpu.width > 0 && gpu.height > 0) {
                        graphics_size_window(ratio);
                    }
                    graphics_safe_text(window, width, height, safe, sizeof safe);
                    snprintf(event, sizeof event, "resize\n%d\n%d%s", width, height, safe);
                }
                break;
            case SDL_EVENT_KEY_DOWN_TYPE:
            case SDL_EVENT_KEY_UP_TYPE:
                graphics_key_name(happened.key.key, key, sizeof key);
                if (happened.type == SDL_EVENT_KEY_DOWN_TYPE) {
                    // Every press, repeats too, with the keys held: "s" Shift,
                    // "c" Control, "a" Alt, "m" Meta (Command, Windows).
                    uint16_t held = happened.key.modifiers;
                    char press[160];
                    snprintf(press, sizeof press, "key_press\n%s\n%s%s%s%s\n%d", key,
                             held & 0x0003 ? "s" : "", held & 0x00C0 ? "c" : "",
                             held & 0x0300 ? "a" : "", held & 0x0C00 ? "m" : "",
                             happened.key.repeat ? 1 : 0);
                    graphics_send(press);
                    changed = true;
                }
                if (happened.key.repeat) {
                    break;
                }
                snprintf(event, sizeof event, "%s\n%s",
                         happened.type == SDL_EVENT_KEY_DOWN_TYPE ? "key_down" : "key_up", key);
                break;
            case SDL_EVENT_TEXT_EDITING_TYPE: {
                // What an input method is composing ("" when it ends).
                const char *composing = happened.editing.text != NULL ? happened.editing.text : "";
                char *edited = malloc(strlen(composing) + 16);
                sprintf(edited, "composing\n%s", composing);
                graphics_send(edited);
                free(edited);
                changed = true;
                break;
            }
            case SDL_EVENT_TEXT_INPUT_TYPE:
                if (happened.text.text != NULL) {
                    char *typed = malloc(strlen(happened.text.text) + 8);
                    sprintf(typed, "text\n%s", happened.text.text);
                    graphics_send(typed);
                    free(typed);
                    changed = true;
                }
                break;
            case SDL_EVENT_MOUSE_MOTION_TYPE:
                if (graphics_finger_mouse(happened.motion.which)) {
                    break;
                }
                if (!graphics_locked) {
                    graphics_mouse_x = happened.motion.x;
                    graphics_mouse_y = happened.motion.y;
                }
                graphics_pointer_text(event, sizeof event, "pointer_move", graphics_mouse_x,
                                      graphics_mouse_y, 0, 1,
                                      graphics_mouse_kind(happened.motion.which),
                                      happened.motion.moved_x, happened.motion.moved_y);
                break;
            case SDL_EVENT_FINGER_DOWN_TYPE:
            case SDL_EVENT_FINGER_UP_TYPE:
            case SDL_EVENT_FINGER_MOTION_TYPE:
            case SDL_EVENT_FINGER_CANCELED_TYPE:
                graphics_finger_event(&happened, other != NULL ? other->width : width,
                                      other != NULL ? other->height : height, event, sizeof event);
                break;
            case SDL_EVENT_MOUSE_BUTTON_DOWN_TYPE:
            case SDL_EVENT_MOUSE_BUTTON_UP_TYPE:
                if (graphics_finger_mouse(happened.button.which)) {
                    break;
                }
                graphics_pointer_text(
                    event, sizeof event,
                    happened.type == SDL_EVENT_MOUSE_BUTTON_DOWN_TYPE ? "pointer_down"
                                                                      : "pointer_up",
                    graphics_locked ? graphics_mouse_x : happened.button.x,
                    graphics_locked ? graphics_mouse_y : happened.button.y,
                    happened.button.button, 1, graphics_mouse_kind(happened.button.which), 0, 0);
                break;
            case SDL_EVENT_GAMEPAD_ADDED_TYPE:
            case SDL_EVENT_GAMEPAD_REMOVED_TYPE:
            case SDL_EVENT_GAMEPAD_BUTTON_DOWN_TYPE:
            case SDL_EVENT_GAMEPAD_BUTTON_UP_TYPE:
            case SDL_EVENT_GAMEPAD_AXIS_MOTION_TYPE:
                graphics_pad_event(&happened, event, sizeof event);
                break;
            case SDL_EVENT_DROP_BEGIN_TYPE:
                free(graphics_dropped);
                graphics_dropped = NULL;
                graphics_dropped_length = 0;
                break;
            case SDL_EVENT_DROP_POSITION_TYPE:
                drop_x = happened.drop.x;
                drop_y = happened.drop.y;
                break;
            case SDL_EVENT_DROP_FILE_TYPE:
                if (happened.drop.data != NULL) {
                    graphics_drop_add(happened.drop.data);
                }
                break;
            case SDL_EVENT_DROP_COMPLETE_TYPE:
                // Where it was let go: the complete event's place, else the
                // last seen while dragging.
                if (happened.drop.x != 0 || happened.drop.y != 0) {
                    drop_x = happened.drop.x;
                    drop_y = happened.drop.y;
                }
                graphics_drop_send(drop_x, drop_y);
                changed = true;
                break;
            case SDL_EVENT_MOUSE_WHEEL_TYPE: {
                // In pixels, as a browser gives them: positive `y` scrolls
                // down (the content moves up), a notch some 50 pixels.
                double flipped = happened.wheel.direction == 1 ? -1.0 : 1.0;
                snprintf(event, sizeof event, "wheel\n%.9g\n%.9g\n%.9g\n%.9g",
                         flipped * happened.wheel.x * 50.0, -flipped * happened.wheel.y * 50.0,
                         happened.wheel.mouse_x, happened.wheel.mouse_y);
                break;
            }
            default:
                break;
            }
            if (event[0] != '\0' && other != NULL) {
                // A pointer in another window: told as that window's.
                char *told = malloc(strlen(event) + strlen(other->id) + 16);
                sprintf(told, "in_window\n%s\n%s", other->id, event);
                graphics_send(told);
                free(told);
                changed = true;
            } else if (event[0] != '\0') {
                graphics_send(event);
                changed = true;
            }
        }
        if (!running) {
            break;
        }
        if (graphics_fire_timers()) {
            changed = true;
        }
        graphics_fire_notices();
        if (graphics_send_answers()) {
            changed = true;
        }
        if (graphics_access_answer()) {
            changed = true;
        }
        if (graphics_media_tell()) {
            changed = true;
        }
        uint64_t now = sdl.GetTicksNS();
        again = again || graphics_other_count > 0 || graphics_media_count > 0;
        if (settings.frames) {
            snprintf(event, sizeof event, "frame\n%.17g\n%d\n%d", (double)(now - last) / 1e9,
                     width, height);
            graphics_send(event);
            changed = true;
        }
        last = now;
        if (graphics_phone && !away) {
            if (graphics_renew_surface(window)) {
                changed = again = true;
            }
            if (gpu.surface == NULL && sdl.DelayNS != NULL) {
                // Between two surfaces: the next one comes shortly, or SDL
                // tells that the app goes away.
                sdl.DelayNS(4000000);
            }
        }
        if (!changed || gpu.width == 0 || gpu.height == 0 || gpu.surface == NULL) {
            continue;
        }
        changed = false;
        bool same = !graphics_encode_last(width, height, again);
        if (graphics_asked_title != NULL) {
            sdl.SetWindowTitle(window, graphics_asked_title);
            free(graphics_asked_title);
            graphics_asked_title = NULL;
        }
        if (graphics_frame.quit || graphics_asked_quit) {
            break;
        }
        if (same) {
            // Nothing to draw: the next frame when it would have come.
            double spent = (double)(sdl.GetTicksNS() - now);
            if (settings.frames && spent < every && sdl.DelayNS != NULL) {
                sdl.DelayNS((uint64_t)(every - spent));
            }
            graphics_timed(now / 1e6, spent / 1e6);
            shown = 0;
            continue;
        }
        double work = (double)(sdl.GetTicksNS() - now);
        pthread_mutex_lock(&graphics_surface_lock);
        if (graphics_surface_lost) {
            // Android took the surface back since: drawn on the next one.
            pthread_mutex_unlock(&graphics_surface_lock);
            changed = again = true;
            continue;
        }
        WGPUSurfaceTexture next = {0};
        wgpu.SurfaceGetCurrentTexture(gpu.surface, &next);
        if (next.status != WGPUSurfaceGetCurrentTextureStatus_SuccessOptimal &&
            next.status != WGPUSurfaceGetCurrentTextureStatus_SuccessSuboptimal) {
            if (next.texture != NULL) {
                wgpu.TextureRelease(next.texture);
            }
            pthread_mutex_unlock(&graphics_surface_lock);
            graphics_size_textures();
            changed = again = true;
            continue;
        }
        again = false;
        WGPUTextureView view = wgpu.TextureCreateView(next.texture, NULL);
        uint64_t drawing = sdl.GetTicksNS();
        graphics_draw(view);
        uint64_t drawn = sdl.GetTicksNS();
        graphics_timed(now / 1e6, (work + (double)(drawn - drawing)) / 1e6);
        if (shown != 0) {
            // (Between 60 and 240 a second, whatever held one up.)
            double passed = fmin(fmax((double)(now - shown), 1e9 / 240.0), 1e9 / 60.0);
            every += (passed - every) / 8.0;
        }
        shown = now;
        wgpu.SurfacePresent(gpu.surface);
        wgpu.TextureViewRelease(view);
        wgpu.TextureRelease(next.texture);
        pthread_mutex_unlock(&graphics_surface_lock);
        graphics_others_follow(true);
        graphics_others_draw();
    }
#ifdef DESTRIER_WINDOWS
    graphics_tray_remove();
#endif
    graphics_others_close();
    sdl.DestroyWindow(window);
    sdl.Quit();
}

#endif
