// A small C library for tests/cases/run/foreign_structs.dst: structs by
// value, arrays and callbacks.
#include <math.h>
#include <stddef.h>
#include <stdint.h>

typedef struct Point {
    double x;
    double y;
} Point;

typedef struct Pixel {
    uint8_t red;
    uint8_t green;
    uint8_t blue;
    int32_t weight;
    float alpha;
    _Bool lit;
} Pixel;

double distance(Point a, Point b) {
    return sqrt((a.x - b.x) * (a.x - b.x) + (a.y - b.y) * (a.y - b.y));
}

Point middle(Point a, Point b) {
    Point found = {(a.x + b.x) / 2, (a.y + b.y) / 2};
    return found;
}

Pixel brighter(Pixel pixel) {
    pixel.red = (uint8_t)(pixel.red + 10);
    pixel.weight *= 2;
    pixel.alpha /= 2;
    pixel.lit = !pixel.lit;
    return pixel;
}

int64_t total(const int32_t *values, size_t count) {
    int64_t sum = 0;
    for (size_t index = 0; index < count; index++) {
        sum += values[index];
    }
    return sum;
}

double average(const float *values, size_t count) {
    double sum = 0;
    for (size_t index = 0; index < count; index++) {
        sum += values[index];
    }
    return count > 0 ? sum / (double)count : 0;
}

// Calls `each` on 1..count and sums what it gives.
int64_t sum_with(int32_t count, int64_t (*each)(int32_t)) {
    int64_t sum = 0;
    for (int32_t number = 1; number <= count; number++) {
        sum += each(number);
    }
    return sum;
}

void visit(int32_t count, void (*each)(int32_t, double)) {
    for (int32_t number = 0; number < count; number++) {
        each(number, number * 0.5);
    }
}

// Calls `keep` with a callback of its own, as a library calling back into
// one that calls it again would.
int32_t count_kept(int32_t count, _Bool (*keep)(int32_t)) {
    int32_t kept = 0;
    for (int32_t number = 0; number < count; number++) {
        kept += keep(number) ? 1 : 0;
    }
    return kept;
}
