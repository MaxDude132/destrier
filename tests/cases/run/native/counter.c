// A small C library for tests/cases/run/foreign_handles.dst: counters the
// program owns through a handle, and a count of those released.
#include <stdlib.h>

typedef struct Counter {
    long value;
} Counter;

static int released = 0;

Counter *counter_new(long start) {
    Counter *counter = malloc(sizeof *counter);
    counter->value = start;
    return counter;
}

long counter_add(Counter *counter, long amount) {
    counter->value += amount;
    return counter->value;
}

void counter_free(Counter *counter) {
    released++;
    free(counter);
}

int counters_released(void) {
    return released;
}

Counter *counter_none(void) {
    return NULL;
}
