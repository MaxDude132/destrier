// The `graphics` module's runtime part: an app's window (or, in a page, its
// canvas), its events, and the drawing of the frames its `draw` gives.
//
// A frame crosses from Destrier as a flat `List<Float>`, a draw list (see
// `library/graphics.dst`, "The draw list"). The encoder below turns it into
// triangles, each vertex already in clip space with its color, cut into
// segments that are drawn with or without depth (2D items and 3D scenes).
// The encoder is the same in a native program and in a page; only the GPU
// part differs:
//
// - natively, SDL3 gives the window and its events and wgpu-native (the
//   `webgpu.h` API over Vulkan or Metal) draws. Both are loaded when the app
//   starts (dlopen), like libcurl for `http`, so a program that draws needs
//   them installed (or beside it) but `dst` does not link them;
// - in a page, `destrier.js` reads the vertices from the WebAssembly memory
//   and draws them with the browser's WebGPU.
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

// ----- The encoder -------------------------------------------------------------

// What each item of a draw list starts with.
enum {
    GRAPHICS_CLEAR = 1,     // r g b a
    GRAPHICS_BEGIN_3D = 2,  // eye(3) target(3) up(3) fov near far light(3) ambient
    GRAPHICS_END_3D = 3,
    GRAPHICS_POLYGON = 10,  // transform(6) color(4) count points(2 * count)
    GRAPHICS_RECTANGLE = 11,  // transform(6) color(4) x y width height
    GRAPHICS_ELLIPSE = 12,  // transform(6) color(4) x y radius_x radius_y
    GRAPHICS_BOX = 20,      // model(16, by columns) color(4) width height depth
    GRAPHICS_SPHERE = 21,   // model(16) color(4) radius
    GRAPHICS_QUIT = 100,
    GRAPHICS_TITLE = 101,   // count bytes(count)
};

// Floats per vertex: the position in clip space (x y z w), then r g b a.
#define GRAPHICS_VERTEX_FLOATS 8

typedef struct GraphicsSegment {
    uint32_t first;    // first vertex
    uint32_t count;    // vertices
    int32_t depth;     // drawn with depth (a 3D scene)
    int32_t clear_depth;  // starts a 3D scene: its depth starts empty
} GraphicsSegment;

typedef struct GraphicsFrame {
    float clear[4];
    float *vertices;
    size_t vertex_count;
    size_t vertex_capacity;
    GraphicsSegment *segments;
    size_t segment_count;
    size_t segment_capacity;
    const char *problem;  // a malformed draw list, or NULL
    int32_t quit;         // the app asked to stop
    int32_t titled;       // the app gave a new title
    char title[256];
} GraphicsFrame;

typedef struct GraphicsCamera {
    double view_projection[16];  // by columns
    double light[3];             // toward the light, unit length
    double ambient;
} GraphicsCamera;

static void graphics_frame_reset(GraphicsFrame *frame) {
    frame->clear[0] = frame->clear[1] = frame->clear[2] = 0.0f;
    frame->clear[3] = 1.0f;
    frame->vertex_count = 0;
    frame->segment_count = 0;
    frame->problem = NULL;
    frame->quit = 0;
    frame->titled = 0;
}

static void graphics_segment(GraphicsFrame *frame, int depth, int clear_depth) {
    if (!clear_depth && frame->segment_count > 0) {
        GraphicsSegment *last = &frame->segments[frame->segment_count - 1];
        if (last->depth == depth) {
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
    };
}

static void graphics_vertex(GraphicsFrame *frame, const double clip[4], const double color[4]) {
    if (frame->vertex_count == frame->vertex_capacity) {
        frame->vertex_capacity = frame->vertex_capacity == 0 ? 1024 : frame->vertex_capacity * 2;
        frame->vertices = realloc(frame->vertices,
                                  frame->vertex_capacity * GRAPHICS_VERTEX_FLOATS * sizeof(float));
    }
    float *out = frame->vertices + frame->vertex_count * GRAPHICS_VERTEX_FLOATS;
    for (int index = 0; index < 4; index++) {
        out[index] = (float)clip[index];
        out[4 + index] = (float)color[index];
    }
    frame->vertex_count++;
    frame->segments[frame->segment_count - 1].count++;
}

// A point of a 2D item: through its transform (a b c d e f: x' = a x + c y
// + e, y' = b x + d y + f, in logical pixels), then into clip space.
static void graphics_point_2d(GraphicsFrame *frame, const double *transform, double x, double y,
                              const double color[4], double width, double height) {
    double px = transform[0] * x + transform[2] * y + transform[4];
    double py = transform[1] * x + transform[3] * y + transform[5];
    double clip[4] = {px / width * 2.0 - 1.0, 1.0 - py / height * 2.0, 0.0, 1.0};
    graphics_vertex(frame, clip, color);
}

// A convex polygon, as a fan of triangles.
static void graphics_fan(GraphicsFrame *frame, const double *transform, const double *points,
                         int64_t count, const double color[4], double width, double height) {
    for (int64_t index = 1; index + 1 < count; index++) {
        graphics_point_2d(frame, transform, points[0], points[1], color, width, height);
        graphics_point_2d(frame, transform, points[2 * index], points[2 * index + 1], color, width,
                          height);
        graphics_point_2d(frame, transform, points[2 * index + 2], points[2 * index + 3], color,
                          width, height);
    }
}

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
    camera->light[0] = values[12];
    camera->light[1] = values[13];
    camera->light[2] = values[14];
    graphics_normalize(camera->light);
    camera->ambient = values[15];
}

// A triangle of a 3D item: its corners in the item's own space, through its
// model matrix, lit by the camera's light (one normal for the triangle).
static void graphics_triangle_3d(GraphicsFrame *frame, const GraphicsCamera *camera,
                                 const double model[16], const double corners[3][3],
                                 const double normal_in[3], const double color[4]) {
    double world[3][4];
    for (int corner = 0; corner < 3; corner++) {
        for (int row = 0; row < 4; row++) {
            world[corner][row] = model[row] * corners[corner][0] + model[4 + row] * corners[corner][1] +
                                 model[8 + row] * corners[corner][2] + model[12 + row];
        }
    }
    double normal[3];
    for (int row = 0; row < 3; row++) {
        normal[row] = model[row] * normal_in[0] + model[4 + row] * normal_in[1] +
                      model[8 + row] * normal_in[2];
    }
    graphics_normalize(normal);
    double facing = normal[0] * camera->light[0] + normal[1] * camera->light[1] +
                    normal[2] * camera->light[2];
    double lit = camera->ambient + (1.0 - camera->ambient) * (facing > 0.0 ? facing : 0.0);
    double shade[4] = {color[0] * lit, color[1] * lit, color[2] * lit, color[3]};
    const double *matrix = camera->view_projection;
    for (int corner = 0; corner < 3; corner++) {
        double clip[4];
        for (int row = 0; row < 4; row++) {
            clip[row] = matrix[row] * world[corner][0] + matrix[4 + row] * world[corner][1] +
                        matrix[8 + row] * world[corner][2] + matrix[12 + row] * world[corner][3];
        }
        graphics_vertex(frame, clip, shade);
    }
}

static void graphics_box(GraphicsFrame *frame, const GraphicsCamera *camera, const double model[16],
                         const double color[4], double width, double height, double depth) {
    double x = width / 2.0, y = height / 2.0, z = depth / 2.0;
    // Each face: its normal and its corners, counterclockwise seen from outside.
    static const double faces[6][7] = {
        {1, 0, 0, 1, -1, -1},  {-1, 0, 0, -1, -1, 1}, {0, 1, 0, -1, 1, -1},
        {0, -1, 0, -1, -1, 1}, {0, 0, 1, -1, -1, 1},  {0, 0, -1, 1, -1, -1},
    };
    for (int face = 0; face < 6; face++) {
        const double *normal = faces[face];
        // Two axes across the face, so that (first x second) is the normal.
        double first[3], second[3];
        if (normal[0] != 0.0) {
            first[0] = 0, first[1] = normal[0], first[2] = 0;
            second[0] = 0, second[1] = 0, second[2] = 1;
        } else if (normal[1] != 0.0) {
            first[0] = 0, first[1] = 0, first[2] = normal[1];
            second[0] = 1, second[1] = 0, second[2] = 0;
        } else {
            first[0] = normal[2], first[1] = 0, first[2] = 0;
            second[0] = 0, second[1] = 1, second[2] = 0;
        }
        double corners[4][3];
        static const double signs[4][2] = {{-1, -1}, {1, -1}, {1, 1}, {-1, 1}};
        for (int corner = 0; corner < 4; corner++) {
            for (int axis = 0; axis < 3; axis++) {
                double unit = normal[axis] + signs[corner][0] * first[axis] +
                              signs[corner][1] * second[axis];
                double half = axis == 0 ? x : axis == 1 ? y : z;
                corners[corner][axis] = unit * half;
            }
        }
        const double one[3][3] = {
            {corners[0][0], corners[0][1], corners[0][2]},
            {corners[1][0], corners[1][1], corners[1][2]},
            {corners[2][0], corners[2][1], corners[2][2]},
        };
        const double two[3][3] = {
            {corners[0][0], corners[0][1], corners[0][2]},
            {corners[2][0], corners[2][1], corners[2][2]},
            {corners[3][0], corners[3][1], corners[3][2]},
        };
        graphics_triangle_3d(frame, camera, model, one, normal, color);
        graphics_triangle_3d(frame, camera, model, two, normal, color);
    }
}

static void graphics_sphere(GraphicsFrame *frame, const GraphicsCamera *camera,
                            const double model[16], const double color[4], double radius) {
    enum { RINGS = 16, SLICES = 32 };
    const double pi = 3.14159265358979323846;
    for (int ring = 0; ring < RINGS; ring++) {
        double top = pi * ring / RINGS, bottom = pi * (ring + 1) / RINGS;
        for (int slice = 0; slice < SLICES; slice++) {
            double left = 2 * pi * slice / SLICES, right = 2 * pi * (slice + 1) / SLICES;
            double points[4][3];
            const double angles[4][2] = {{top, left}, {bottom, left}, {bottom, right}, {top, right}};
            for (int corner = 0; corner < 4; corner++) {
                points[corner][0] = radius * sin(angles[corner][0]) * cos(angles[corner][1]);
                points[corner][1] = radius * cos(angles[corner][0]);
                points[corner][2] = -radius * sin(angles[corner][0]) * sin(angles[corner][1]);
            }
            double middle[3] = {
                (points[0][0] + points[2][0]) / 2,
                (points[0][1] + points[2][1]) / 2,
                (points[0][2] + points[2][2]) / 2,
            };
            graphics_normalize(middle);
            const double one[3][3] = {
                {points[0][0], points[0][1], points[0][2]},
                {points[1][0], points[1][1], points[1][2]},
                {points[2][0], points[2][1], points[2][2]},
            };
            const double two[3][3] = {
                {points[0][0], points[0][1], points[0][2]},
                {points[2][0], points[2][1], points[2][2]},
                {points[3][0], points[3][1], points[3][2]},
            };
            if (ring > 0) {
                graphics_triangle_3d(frame, camera, model, one, middle, color);
            }
            if (ring < RINGS - 1) {
                graphics_triangle_3d(frame, camera, model, two, middle, color);
            }
        }
    }
}

// Turns a draw list into the frame's triangles, for a surface of `width` by
// `height` logical pixels.
static void graphics_encode(GraphicsFrame *frame, const double *list, int64_t length, double width,
                            double height) {
    graphics_frame_reset(frame);
    graphics_segment(frame, 0, 0);
    GraphicsCamera camera;
    int in_3d = 0;
    int64_t at = 0;
#define GRAPHICS_NEED(count)                    \
    if (at + (count) > length) {                \
        frame->problem = "a draw list ends early"; \
        return;                                 \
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
        case GRAPHICS_BEGIN_3D:
            GRAPHICS_NEED(16);
            graphics_camera(&camera, list + at, width / height);
            at += 16;
            in_3d = 1;
            graphics_segment(frame, 1, 1);
            break;
        case GRAPHICS_END_3D:
            in_3d = 0;
            graphics_segment(frame, 0, 0);
            break;
        case GRAPHICS_POLYGON: {
            GRAPHICS_NEED(11);
            int64_t count = (int64_t)list[at + 10];
            GRAPHICS_NEED(11 + 2 * count);
            if (!in_3d) {
                graphics_fan(frame, list + at, list + at + 11, count, list + at + 6, width, height);
            }
            at += 11 + 2 * count;
            break;
        }
        case GRAPHICS_RECTANGLE: {
            GRAPHICS_NEED(14);
            const double *box = list + at + 10;
            double points[8] = {
                box[0], box[1], box[0] + box[2], box[1],
                box[0] + box[2], box[1] + box[3], box[0], box[1] + box[3],
            };
            if (!in_3d) {
                graphics_fan(frame, list + at, points, 4, list + at + 6, width, height);
            }
            at += 14;
            break;
        }
        case GRAPHICS_ELLIPSE: {
            GRAPHICS_NEED(14);
            const double *shape = list + at + 10;
            enum { SIDES = 64 };
            double points[2 * SIDES];
            for (int side = 0; side < SIDES; side++) {
                double angle = 2.0 * 3.14159265358979323846 * side / SIDES;
                points[2 * side] = shape[0] + shape[2] * cos(angle);
                points[2 * side + 1] = shape[1] + shape[3] * sin(angle);
            }
            if (!in_3d) {
                graphics_fan(frame, list + at, points, SIDES, list + at + 6, width, height);
            }
            at += 14;
            break;
        }
        case GRAPHICS_BOX:
            GRAPHICS_NEED(23);
            if (in_3d) {
                graphics_box(frame, &camera, list + at, list + at + 16, list[at + 20], list[at + 21],
                             list[at + 22]);
            }
            at += 23;
            break;
        case GRAPHICS_SPHERE:
            GRAPHICS_NEED(21);
            if (in_3d) {
                graphics_sphere(frame, &camera, list + at, list + at + 16, list[at + 20]);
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
static GraphicsFrame graphics_frame;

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
    }
}

static void graphics_encode_last(double width, double height) {
    if (graphics_list == NULL) {
        graphics_frame_reset(&graphics_frame);
        graphics_segment(&graphics_frame, 0, 0);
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
    X(ShaderModuleRelease)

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
// depth), the vertex buffer, and the textures drawn into (4x multisampled,
// with depth).
static struct {
    WGPUInstance instance;
    WGPUAdapter adapter;
    WGPUDevice device;
    WGPUQueue queue;
    WGPUSurface surface;  // NULL when drawing off screen
    WGPUTextureFormat format;
    WGPURenderPipeline flat;
    WGPURenderPipeline deep;
    WGPUBuffer vertices;
    uint64_t vertex_size;
    uint32_t width, height;  // in pixels
    WGPUTexture color;       // multisampled
    WGPUTexture depth;
    WGPUTexture target;      // off screen only
} gpu;

#define GRAPHICS_SAMPLES 4

static const char graphics_shader[] =
    "struct Out {\n"
    "    @builtin(position) position: vec4f,\n"
    "    @location(0) color: vec4f,\n"
    "}\n"
    "@vertex fn vertex_main(@location(0) position: vec4f, @location(1) color: vec4f) -> Out {\n"
    "    var out: Out;\n"
    "    out.position = position;\n"
    "    out.color = color;\n"
    "    return out;\n"
    "}\n"
    "@fragment fn fragment_main(in: Out) -> @location(0) vec4f {\n"
    "    return in.color;\n"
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

static WGPURenderPipeline graphics_pipeline(WGPUShaderModule shader, bool depth) {
    WGPUVertexAttribute attributes[2] = {
        {.format = WGPUVertexFormat_Float32x4, .offset = 0, .shaderLocation = 0},
        {.format = WGPUVertexFormat_Float32x4, .offset = 16, .shaderLocation = 1},
    };
    WGPUVertexBufferLayout buffer = {
        .stepMode = WGPUVertexStepMode_Vertex,
        .arrayStride = GRAPHICS_VERTEX_FLOATS * sizeof(float),
        .attributeCount = 2,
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
        .layout = NULL,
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

static void graphics_start_pipelines(void) {
    WGPUShaderSourceWGSL source = {
        .chain = {.sType = WGPUSType_ShaderSourceWGSL},
        .code = graphics_text(graphics_shader),
    };
    WGPUShaderModuleDescriptor descriptor = {.nextInChain = &source.chain,
                                             .label = graphics_text("destrier")};
    WGPUShaderModule shader = wgpu.DeviceCreateShaderModule(gpu.device, &descriptor);
    gpu.flat = graphics_pipeline(shader, false);
    gpu.deep = graphics_pipeline(shader, true);
    wgpu.ShaderModuleRelease(shader);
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
    if (needed > gpu.vertex_size) {
        if (gpu.vertices != NULL) {
            wgpu.BufferRelease(gpu.vertices);
        }
        uint64_t size = gpu.vertex_size == 0 ? 65536 : gpu.vertex_size;
        while (size < needed) {
            size *= 2;
        }
        WGPUBufferDescriptor descriptor = {
            .usage = WGPUBufferUsage_Vertex | WGPUBufferUsage_CopyDst,
            .size = size,
        };
        gpu.vertices = wgpu.DeviceCreateBuffer(gpu.device, &descriptor);
        gpu.vertex_size = size;
    }
    if (needed > 0) {
        wgpu.QueueWriteBuffer(gpu.queue, gpu.vertices, 0, frame->vertices, needed);
    }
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
