// For foreign_outs.dst: output parameters and arrays of pointers.
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>

typedef struct Item {
    int64_t price;
} Item;

// Gives 0 and an item, or 1 and why not.
int32_t item_make(int64_t price, Item **item, int32_t *problem) {
    if (price < 0) {
        *problem = 7;
        return 1;
    }
    *item = malloc(sizeof **item);
    (*item)->price = price;
    return 0;
}

int64_t item_total(Item *const *items, size_t count) {
    int64_t total = 0;
    for (size_t index = 0; index < count; index++) {
        total += items[index] == NULL ? 0 : items[index]->price;
    }
    return total;
}

void item_free(Item *item) {
    free(item);
}

// Returns nothing: every answer is written.
void divide(int32_t *quotient, int32_t number, int32_t *rest, int32_t by, bool *even) {
    *quotient = number / by;
    *rest = number % by;
    *even = number % by == 0;
}

void halve(int32_t number, float *half) {
    *half = (float)number / 2;
}
