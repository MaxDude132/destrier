// What lists, maps and sets offer.
// Part of the runtime of every program: see runtime.c.

// ----- Library: lists --------------------------------------------------------

typedef bool (*EqualFunction)(void *left, void *right);
typedef int64_t (*CompareFunction)(void *left, void *right);

static inline char *element_at(const List *list, int64_t index) {
    return (char *)list->data + index * list->element->size;
}

static inline void retain_element(const TypeInfo *element, void *slot) {
    if (element->retain != NULL) {
        element->retain(slot);
    }
}

// A new list holding (retained) copies of `count` elements from `first`.
static List *copy_elements(const TypeInfo *element, const char *first, int64_t count) {
    List *copy = destrier_list_new(element, count);
    memcpy(copy->data, first, (size_t)(count * element->size));
    for (int64_t index = 0; index < count; index++) {
        retain_element(element, copy->data + index * element->size);
    }
    return copy;
}

// Elements from `start` up to (not including) `end`, both clamped.
List *destrier_list_slice(List *list, int64_t start, int64_t end) {
    if (start < 0) {
        start = 0;
    }
    if (end > list->length) {
        end = list->length;
    }
    if (end <= start) {
        return destrier_list_new(list->element, 0);
    }
    if (start == 0 && end == list->length) {
        destrier_retain(list);
        return list;
    }
    return copy_elements(list->element, element_at(list, start), end - start);
}

List *destrier_list_reversed(List *list);

// The last `count` items, the last one first.
List *destrier_list_last_reversed(List *list, int64_t count) {
    int64_t length = list->length;
    int64_t start = count <= 0 ? length : count >= length ? 0 : length - count;
    if (start == 0) {
        return destrier_list_reversed(list);
    }
    List *last = destrier_list_slice(list, start, length);
    List *reversed = destrier_list_reversed(last);
    destrier_release(last);
    return reversed;
}

List *destrier_list_reversed(List *list) {
    int64_t size = list->element->size;
    List *reversed = destrier_list_new(list->element, list->length);
    if (size == 8) {
        const uint64_t *from = (const uint64_t *)list->data;
        uint64_t *to = (uint64_t *)reversed->data;
        uint64_t all = 1;
        for (int64_t index = 0; index < list->length; index++) {
            to[list->length - 1 - index] = from[index];
            all &= from[index];
        }
        // Small Ints (low bit set) hold nothing to retain.
        bool plain = list->element->retain == destrier_retain_int_slot && (all & 1);
        if (list->element->retain != NULL && !plain) {
            for (int64_t index = 0; index < list->length; index++) {
                slot_retain(list->element, &to[index]);
            }
        }
        return reversed;
    }
    for (int64_t index = 0; index < list->length; index++) {
        char *slot = reversed->data + (list->length - 1 - index) * size;
        memcpy(slot, element_at(list, index), (size_t)size);
        retain_element(list->element, slot);
    }
    return reversed;
}

// A copy with `item` (owned, moved in) added at the end.
List *destrier_list_append(List *list, void *item) {
    int64_t size = list->element->size;
    List *longer = destrier_list_new(list->element, list->length + 1);
    memcpy(longer->data, list->data, (size_t)(list->length * size));
    for (int64_t index = 0; index < list->length; index++) {
        retain_element(list->element, longer->data + index * size);
    }
    memcpy(longer->data + list->length * size, item, (size_t)size);
    return longer;
}

// The bytes a block from `malloc` really holds, or 0 when unknown.
static size_t usable_bytes(void *memory) {
#if defined(DESTRIER_MIMALLOC)
    return mi_usable_size(memory);
#elif defined(__GLIBC__)
    return malloc_usable_size(memory);
#elif defined(__APPLE__)
    return malloc_size(memory);
#else
    (void)memory;
    return 0;
#endif
}

// Like `destrier_list_append`, but `list` is owned and given up (the compiler
// passes a binding read for the last time, see src/codegen/reuse.rs). When
// nothing else holds it (its count is 1), the item is added in place: the
// list grows into the room its memory block has, or doubles, so that
// building a list one item at a time takes linear time. Nothing else can
// see the change.
List *destrier_list_append_owned(List *list, void *item) {
    if (atomic_load_explicit(&list->header.count, memory_order_acquire) != 1) {
        List *longer = destrier_list_append(list, item);
        destrier_release(list);
        return longer;
    }
    int64_t size = list->element->size;
    size_t needed = sizeof(List) + (size_t)((list->length + 1) * size);
    if (usable_bytes(list) < needed) {
        size_t grown = sizeof(List) + (size_t)(list->length * 2 * size);
        if (grown < needed) {
            grown = needed;
        }
        list = object_resize(list, grown);
    }
    memcpy(list->data + list->length * size, item, (size_t)size);
    list->length++;
    return list;
}

List *destrier_list_append_all(List *list, List *other) {
    if (other->length == 0) {
        destrier_retain(list);
        return list;
    }
    if (list->length == 0) {
        destrier_retain(other);
        return other;
    }
    int64_t size = list->element->size;
    List *joined = destrier_list_new(list->element, list->length + other->length);
    memcpy(joined->data, list->data, (size_t)(list->length * size));
    memcpy(joined->data + list->length * size, other->data, (size_t)(other->length * size));
    for (int64_t index = 0; index < joined->length; index++) {
        retain_element(list->element, joined->data + index * size);
    }
    return joined;
}

// Like `destrier_list_append_all`, but `list` is owned and given up, as in
// `destrier_list_append_owned`: the items of `other` (borrowed) are added in
// place when nothing else holds the list.
List *destrier_list_append_all_owned(List *list, List *other) {
    if (other->length == 0) {
        return list;
    }
    if (atomic_load_explicit(&list->header.count, memory_order_acquire) != 1 ||
        list->length == 0) {
        List *joined = destrier_list_append_all(list, other);
        destrier_release(list);
        return joined;
    }
    int64_t size = list->element->size;
    int64_t length = list->length + other->length;
    size_t needed = sizeof(List) + (size_t)(length * size);
    if (usable_bytes(list) < needed) {
        size_t grown = sizeof(List) + (size_t)(list->length * 2 * size);
        if (grown < needed) {
            grown = needed;
        }
        list = object_resize(list, grown);
    }
    memcpy(list->data + list->length * size, other->data, (size_t)(other->length * size));
    for (int64_t index = list->length; index < length; index++) {
        retain_element(list->element, list->data + index * size);
    }
    list->length = length;
    return list;
}

// The position of the first element equal to `item` (borrowed), or -1.
int64_t destrier_list_index_of(List *list, void *item, EqualFunction equal) {
    for (int64_t index = 0; index < list->length; index++) {
        if (equal(element_at(list, index), item)) {
            return index;
        }
    }
    return -1;
}

// `==` on two lists (borrowed): the same length and equal items in order.
bool destrier_list_equal(List *left, List *right, EqualFunction equal) {
    if (left->length != right->length) {
        return false;
    }
    for (int64_t index = 0; index < left->length; index++) {
        if (!equal(element_at(left, index), element_at(right, index))) {
            return false;
        }
    }
    return true;
}

// Calls a test on each element in order. `mode` 0: the position of the first
// element that passes, 1: of the first that does not (-1 for none), 2: how
// many pass.
int64_t destrier_list_search(List *list, Closure *function, Adapter1 adapter, int64_t mode) {
    int64_t count = 0;
    int64_t size = list->element->size;
    for (int64_t index = 0; index < list->length; index++) {
        char argument[size];
        memcpy(argument, element_at(list, index), (size_t)size);
        retain_element(list->element, argument);
        bool passed = false;
        adapter(function, argument, &passed);
        if (mode == 2) {
            count += passed;
        } else if (passed == (mode == 0)) {
            return index;
        }
    }
    return mode == 2 ? count : -1;
}

// The items of a list of lists, in one list.
List *destrier_list_flatten(List *lists, const TypeInfo *element) {
    int64_t length = 0;
    for (int64_t index = 0; index < lists->length; index++) {
        length += (*(List **)element_at(lists, index))->length;
    }
    List *joined = destrier_list_new(element, length);
    char *next = joined->data;
    for (int64_t index = 0; index < lists->length; index++) {
        List *list = *(List **)element_at(lists, index);
        size_t size = (size_t)(list->length * element->size);
        memcpy(next, list->data, size);
        for (int64_t item = 0; item < list->length; item++) {
            retain_element(element, element_at(list, item));
        }
        next += size;
    }
    joined->length = length;
    return joined;
}

// Sorting (spec-questions item 167). `sorted` sorts the elements
// themselves, not their positions: a copy of the list (or the list itself,
// when the caller gives up the only reference to it) is merge sorted in
// place, so that no comparison has to look an element up through its
// position and no list is gathered at the end. `sorted_by` sorts positions
// by the keys, which it computes once each. Both are stable: runs of
// SORT_RUN elements are first sorted by insertion, then merged, the halves
// taking turns between the data and one scratch buffer (no copy back after
// every pass), and two runs already in order are not merged at all. A list
// of small `Int`s, the commonest sort, is sorted by radix instead.

#define SORT_RUN 24

// Whether `left` (taken first) and `right` are out of order: `right` must
// go before `left`, so a stable sort moves it only then.
#define SORT_BEFORE(order_of) (descending ? (order_of) > 0 : (order_of) < 0)

// Sorts `count` slots of `size` bytes at `data`, stable, comparing the slots
// themselves with `compare`. Always inlined, so that each caller passing a
// known comparison and size compares and moves directly.
//
// With `exact`, runs are one element long and every merge compares: the
// order of the merge sort before item 167, which a comparison that is not a
// total order (NaN, equal to every number) needs to give the same list.
static inline __attribute__((always_inline)) void sort_slots_with(
    char *data, int64_t count, int64_t size, CompareFunction compare, int64_t descending,
    bool exact) {
    if (count < 2) {
        return;
    }
    int64_t run = exact ? 1 : SORT_RUN;
    char held[size];
    for (int64_t low = 0; low < count && !exact; low += SORT_RUN) {
        int64_t high = low + SORT_RUN < count ? low + SORT_RUN : count;
        for (int64_t index = low + 1; index < high; index++) {
            char *slot = data + index * size;
            if (!SORT_BEFORE(compare(slot, slot - size))) {
                continue;
            }
            memcpy(held, slot, (size_t)size);
            int64_t into = index - 1;
            while (into > low && SORT_BEFORE(compare(held, data + (into - 1) * size))) {
                into--;
            }
            memmove(data + (into + 1) * size, data + into * size, (size_t)((index - into) * size));
            memcpy(data + into * size, held, (size_t)size);
        }
    }
    if (count <= run) {
        return;
    }
    char *scratch = allocate_bytes((size_t)(count * size));
    char *from = data;
    char *to = scratch;
    for (int64_t width = run; width < count; width *= 2) {
        for (int64_t low = 0; low < count; low += 2 * width) {
            int64_t middle = low + width < count ? low + width : count;
            int64_t high = low + 2 * width < count ? low + 2 * width : count;
            if (middle == high ||
                (!exact && !SORT_BEFORE(compare(from + middle * size, from + (middle - 1) * size)))) {
                // One run, or two already in order.
                memcpy(to + low * size, from + low * size, (size_t)((high - low) * size));
                continue;
            }
            int64_t left = low;
            int64_t right = middle;
            char *out = to + low * size;
            while (left < middle && right < high) {
                // Take from the right only when it goes strictly first.
                if (SORT_BEFORE(compare(from + right * size, from + left * size))) {
                    memcpy(out, from + right * size, (size_t)size);
                    right++;
                } else {
                    memcpy(out, from + left * size, (size_t)size);
                    left++;
                }
                out += size;
            }
            memcpy(out, from + left * size, (size_t)((middle - left) * size));
            out += (middle - left) * size;
            memcpy(out, from + right * size, (size_t)((high - right) * size));
        }
        char *swap = from;
        from = to;
        to = swap;
    }
    if (from != data) {
        memcpy(data, from, (size_t)(count * size));
    }
    free(scratch);
}

int64_t destrier_compare_int(void *left, void *right);
int64_t destrier_compare_float(void *left, void *right);
int64_t destrier_compare_string(void *left, void *right);

// Two Int words: small ones compare here, big ones in the runtime.
static inline int64_t compare_int_words(void *left, void *right) {
    int64_t a = *(int64_t *)left, b = *(int64_t *)right;
    if (is_small(a) && is_small(b)) {
        return a < b ? -1 : a > b ? 1 : 0;
    }
    return destrier_int_compare(a, b);
}

static inline int64_t compare_float_values(void *left, void *right) {
    double a = *(double *)left;
    double b = *(double *)right;
    return a < b ? -1 : (a > b ? 1 : 0);
}

// Small `Int` words, in increasing order, by radix (least significant digit
// first, at most 8 bits at a time with the differing bits shared out evenly
// between the digits, skipping those all words share: 256 buckets stay in
// cache where 2048 did not). A small
// word is the number shifted left with 1 below, so words keep the order of
// their numbers; flipping the sign bit makes that the order of their bits.
#define RADIX_BITS 8

static void radix_sort_bits(uint64_t *bits, int64_t *positions, int64_t count) {
    // Only the bits that differ between the words are sorted on: small
    // numbers (the common case) need two or three digits of the six, and
    // an Int word's tag bit is always the same.
    uint64_t varying = 0;
    for (int64_t index = 0; index < count; index++) {
        varying |= bits[index] ^ bits[0];
    }
    if (varying == 0) {
        return;
    }
    int low = __builtin_ctzll(varying);
    int high = 64 - __builtin_clzll(varying);
    int digits = (high - low + RADIX_BITS - 1) / RADIX_BITS;
    // The bits shared out evenly: 20 bits are two digits of 10, whose
    // buckets stay in cache better than 11 and 9.
    int width = (high - low + digits - 1) / digits;
    uint32_t (*counts)[1 << RADIX_BITS] = calloc((size_t)digits, sizeof(uint32_t[1 << RADIX_BITS]));
    if (counts == NULL) {
        out_of_memory();
    }
    const uint64_t mask = ((uint64_t)1 << width) - 1;
    for (int64_t index = 0; index < count; index++) {
        for (int digit = 0; digit < digits; digit++) {
            counts[digit][(bits[index] >> (low + digit * width)) & mask]++;
        }
    }
    uint64_t *scratch = allocate_bytes((size_t)count * sizeof(uint64_t));
    int64_t *scratch_positions =
        positions != NULL ? allocate_bytes((size_t)count * sizeof(int64_t)) : NULL;
    uint64_t *from = bits;
    uint64_t *to = scratch;
    int64_t *from_positions = positions;
    int64_t *to_positions = scratch_positions;
    for (int digit = 0; digit < digits; digit++) {
        int shift = low + digit * width;
        uint32_t *count_of = counts[digit];
        if (count_of[(bits[0] >> shift) & mask] == (uint32_t)count) {
            continue;  // every word has this digit
        }
        uint32_t start = 0;
        for (uint64_t bucket = 0; bucket <= mask; bucket++) {
            uint32_t here = count_of[bucket];
            count_of[bucket] = start;
            start += here;
        }
        for (int64_t index = 0; index < count; index++) {
            uint32_t into = count_of[(from[index] >> shift) & mask]++;
            to[into] = from[index];
            if (positions != NULL) {
                to_positions[into] = from_positions[index];
            }
        }
        uint64_t *swap = from;
        from = to;
        to = swap;
        int64_t *swap_positions = from_positions;
        from_positions = to_positions;
        to_positions = swap_positions;
    }
    if (from != bits) {
        memcpy(bits, from, (size_t)count * sizeof(uint64_t));
        if (positions != NULL) {
            memcpy(positions, from_positions, (size_t)count * sizeof(int64_t));
        }
    }
    free(scratch);
    free(scratch_positions);
    free(counts);
}

// Whether a NaN is among `count` slots of `size` bytes (a Float first).
static bool any_nan(const char *slots, int64_t count, int64_t size) {
    bool found = false;
    for (int64_t index = 0; index < count; index++) {
        double value;
        memcpy(&value, slots + index * size, sizeof value);
        found |= isnan(value);
    }
    return found;
}

// Whether all `count` Int words at `words` are small.
static bool all_small(const int64_t *words, int64_t count) {
    bool small = true;
    for (int64_t index = 0; index < count; index++) {
        small &= is_small(words[index]);
    }
    return small;
}

// The bits of a small Int word, in the order of its number (or the
// opposite order).
static inline uint64_t radix_bits(int64_t word, int64_t descending) {
    uint64_t bits = (uint64_t)word ^ ((uint64_t)1 << 63);
    return descending ? ~bits : bits;
}

// Radix sorts count in 32 bits.
#define RADIX_SMALLEST 64
#define RADIX_LARGEST ((int64_t)UINT32_MAX)

// Sorts the elements of a list no other value can see, in place.
static void sort_elements(List *list, CompareFunction compare) {
    int64_t count = list->length;
    if (compare == destrier_compare_int) {
        int64_t *words = (int64_t *)list->data;
        if (count >= RADIX_SMALLEST && count <= RADIX_LARGEST && all_small(words, count)) {
            // The bits sorted are the words, with the sign bit flipped.
            for (int64_t index = 0; index < count; index++) {
                words[index] = (int64_t)radix_bits(words[index], 0);
            }
            radix_sort_bits((uint64_t *)words, NULL, count);
            for (int64_t index = 0; index < count; index++) {
                words[index] = (int64_t)radix_bits(words[index], 0);
            }
        } else {
            sort_slots_with(list->data, count, 8, compare_int_words, 0, false);
        }
    } else if (compare == destrier_compare_float) {
        if (any_nan(list->data, count, 8)) {
            sort_slots_with(list->data, count, 8, compare_float_values, 0, true);
        } else {
            sort_slots_with(list->data, count, 8, compare_float_values, 0, false);
        }
    } else if (list->element->size == 8) {
        sort_slots_with(list->data, count, 8, compare, 0, false);
    } else {
        sort_slots_with(list->data, count, list->element->size, compare, 0, false);
    }
}

// Whether `list` is owned by the caller and by nothing else, so that it can
// change in place (as in `destrier_list_append_owned`).
static bool list_alone(List *list, int64_t owned) {
    return owned && atomic_load_explicit(&list->header.count, memory_order_acquire) == 1;
}

// `list.sorted()`. With `owned`, the caller gives up its reference (a
// temporary or a binding read for the last time, see src/codegen/reuse.rs),
// and a list nothing else holds is sorted in place.
List *destrier_list_sorted(List *list, CompareFunction compare, int64_t owned) {
    List *sorted = list;
    if (!list_alone(list, owned)) {
        sorted = copy_elements(list->element, list->data, list->length);
        if (owned) {
            destrier_release(list);
        }
    }
    sort_elements(sorted, compare);
    return sorted;
}

// The positions `0..count` in the order of their keys (`count` keys of
// `key_size` bytes at `keys`), stable. Small `Int` keys are sorted by radix,
// others as records of the key followed by its position, so that comparing
// two never looks a key up through its position.
static void sort_keyed(int64_t *order, const char *keys, int64_t count, int64_t key_size,
                       CompareFunction compare, int64_t descending) {
    if (compare == destrier_compare_int && count >= RADIX_SMALLEST && count <= RADIX_LARGEST &&
        all_small((const int64_t *)keys, count)) {
        uint64_t *bits = allocate_bytes((size_t)count * sizeof(uint64_t));
        for (int64_t index = 0; index < count; index++) {
            bits[index] = radix_bits(((const int64_t *)keys)[index], descending);
            order[index] = index;
        }
        radix_sort_bits(bits, order, count);
        free(bits);
        return;
    }
    int64_t record = (key_size + 7) / 8 * 8 + 8;
    char *records = allocate_bytes((size_t)((count > 0 ? count : 1) * record));
    for (int64_t index = 0; index < count; index++) {
        memcpy(records + index * record, keys + index * key_size, (size_t)key_size);
        memcpy(records + index * record + record - 8, &index, 8);
    }
    if (compare == destrier_compare_int && record == 16) {
        sort_slots_with(records, count, 16, compare_int_words, descending, false);
    } else if (compare == destrier_compare_float && record == 16) {
        if (any_nan(records, count, 16)) {
            sort_slots_with(records, count, 16, compare_float_values, descending, true);
        } else {
            sort_slots_with(records, count, 16, compare_float_values, descending, false);
        }
    } else if (record == 16) {
        sort_slots_with(records, count, 16, compare, descending, false);
    } else {
        sort_slots_with(records, count, record, compare, descending, false);
    }
    for (int64_t index = 0; index < count; index++) {
        memcpy(&order[index], records + index * record + record - 8, 8);
    }
    free(records);
}

// Sorted by the key the function gives for each element, computed once each.
List *destrier_list_sorted_by(List *list, Closure *function, Adapter1 adapter,
                              const TypeInfo *key_type, CompareFunction compare,
                              int64_t descending, int64_t owned) {
    int64_t count = list->length;
    int64_t size = list->element->size;
    int64_t key_size = key_type->size;
    char *keys = allocate_bytes((size_t)(count > 0 ? count : 1) * (size_t)key_size);
    for (int64_t index = 0; index < count; index++) {
        char argument[size];
        memcpy(argument, element_at(list, index), (size_t)size);
        retain_element(list->element, argument);
        adapter(function, argument, keys + index * key_size);
    }
    int64_t *order = allocate_bytes((size_t)(count > 0 ? count : 1) * sizeof(int64_t));
    sort_keyed(order, keys, count, key_size, compare, descending);
    List *sorted = destrier_list_new(list->element, count);
    for (int64_t index = 0; index < count; index++) {
        memcpy(sorted->data + index * size, element_at(list, order[index]), (size_t)size);
    }
    if (list_alone(list, owned)) {
        // The elements' references move: the old list goes without them.
        list->length = 0;
        destrier_release(list);
    } else {
        for (int64_t index = 0; index < count; index++) {
            retain_element(list->element, sorted->data + index * size);
        }
        if (owned) {
            destrier_release(list);
        }
    }
    if (key_type->release != NULL) {
        for (int64_t index = 0; index < count; index++) {
            key_type->release(keys + index * key_size);
        }
    }
    free(keys);
    free(order);
    return sorted;
}

// `list.minimum_by(key)` and `maximum_by`: the position of the first item
// whose key is the smallest (or, `want_larger`, the largest), or -1 for an
// empty list. Each key is computed once.
int64_t destrier_list_extreme_by(List *list, Closure *function, Adapter1 adapter,
                                 const TypeInfo *key_type, CompareFunction compare,
                                 int64_t want_larger) {
    int64_t count = list->length;
    if (count == 0) {
        return -1;
    }
    int64_t size = list->element->size;
    int64_t key_size = key_type->size;
    char *keys = allocate_bytes((size_t)key_size * 2);
    char *best_key = keys, *key = keys + key_size;
    int64_t best = 0;
    for (int64_t index = 0; index < count; index++) {
        char argument[size];
        memcpy(argument, element_at(list, index), (size_t)size);
        retain_element(list->element, argument);
        adapter(function, argument, index == 0 ? best_key : key);
        if (index == 0) {
            continue;
        }
        int64_t order = compare(key, best_key);
        if (want_larger ? order > 0 : order < 0) {
            char *swap = best_key;
            best_key = key;
            key = swap;
            best = index;
        }
        if (key_type->release != NULL) {
            key_type->release(key);
        }
    }
    if (key_type->release != NULL) {
        key_type->release(best_key);
    }
    free(keys);
    return best;
}

// The order of two lists used as sort keys: by their first items that
// differ, and a list that is the start of the other comes first.
int64_t destrier_list_compare(List *left, List *right, CompareFunction compare) {
    int64_t shared = left->length < right->length ? left->length : right->length;
    for (int64_t index = 0; index < shared; index++) {
        int64_t order = compare(element_at(left, index), element_at(right, index));
        if (order != 0) {
            return order;
        }
    }
    return left->length < right->length ? -1 : left->length > right->length ? 1 : 0;
}

// The position of the first largest (`want_larger`) or smallest element, or
// -1 for an empty list.
int64_t destrier_list_extreme(List *list, CompareFunction compare, int64_t want_larger) {
    if (list->length == 0) {
        return -1;
    }
    int64_t best = 0;
    if (compare == destrier_compare_int) {
        // Small Int words are in the order of their numbers: one pass finds
        // the best word and whether all were small.
        // Four running values, without positions, keep the loop free of
        // one long chain; a second pass finds the first position holding
        // the best.
        const int64_t *words = (const int64_t *)list->data;
        int64_t length = list->length;
        int64_t lanes[4] = {words[0], words[0], words[0], words[0]};
        int64_t small[4] = {words[0], words[0], words[0], words[0]};
        int64_t index = 0;
        if (want_larger) {
            for (; index + 4 <= length; index += 4) {
                for (int lane = 0; lane < 4; lane++) {
                    int64_t word = words[index + lane];
                    lanes[lane] = word > lanes[lane] ? word : lanes[lane];
                    small[lane] &= word;
                }
            }
        } else {
            for (; index + 4 <= length; index += 4) {
                for (int lane = 0; lane < 4; lane++) {
                    int64_t word = words[index + lane];
                    lanes[lane] = word < lanes[lane] ? word : lanes[lane];
                    small[lane] &= word;
                }
            }
        }
        for (; index < length; index++) {
            int64_t word = words[index];
            lanes[0] = (want_larger ? word > lanes[0] : word < lanes[0]) ? word : lanes[0];
            small[0] &= word;
        }
        int64_t value = lanes[0];
        for (int lane = 1; lane < 4; lane++) {
            value = (want_larger ? lanes[lane] > value : lanes[lane] < value) ? lanes[lane] : value;
        }
        if (is_small(small[0] & small[1] & small[2] & small[3])) {
            while (words[best] != value) {
                best++;
            }
            return best;
        }
    }
    for (int64_t index = 1; index < list->length; index++) {
        int64_t order = compare(element_at(list, index), element_at(list, best));
        if (want_larger ? order > 0 : order < 0) {
            best = index;
        }
    }
    return best;
}

String *destrier_list_join(List *list, String *separator) {
    String **items = (String **)list->data;
    int64_t length = list->length > 0 ? separator->length * (list->length - 1) : 0;
    for (int64_t index = 0; index < list->length; index++) {
        length += items[index]->length;
    }
    String *joined = destrier_allocate((int64_t)sizeof(String) + length + 1, NULL);
    joined->length = length;
    int64_t written = 0;
    for (int64_t index = 0; index < list->length; index++) {
        if (index > 0) {
            memcpy(joined->bytes + written, separator->bytes, (size_t)separator->length);
            written += separator->length;
        }
        memcpy(joined->bytes + written, items[index]->bytes, (size_t)items[index]->length);
        written += items[index]->length;
    }
    joined->bytes[length] = '\0';
    return joined;
}

int64_t destrier_list_sum_int(List *list) {
    int64_t *items = (int64_t *)list->data;
    int64_t total = small_word(0);
    for (int64_t index = 0; index < list->length; index++) {
        int64_t next = destrier_int_add(total, items[index]);
        destrier_int_release(total);
        total = next;
    }
    return total;
}

double destrier_list_sum_float(List *list) {
    double *items = (double *)list->data;
    double total = 0.0;
    for (int64_t index = 0; index < list->length; index++) {
        total += items[index];
    }
    return total;
}

// Comparisons the compiler passes for basic element types.
int64_t destrier_compare_int(void *left, void *right) {
    return destrier_int_compare(*(int64_t *)left, *(int64_t *)right);
}

int64_t destrier_compare_float(void *left, void *right) {
    double a = *(double *)left;
    double b = *(double *)right;
    return a < b ? -1 : (a > b ? 1 : 0);
}

int64_t destrier_compare_string(void *left, void *right) {
    return destrier_string_compare(*(String **)left, *(String **)right);
}

// ----- Library: maps and sets ------------------------------------------------
//
// `Map<K, V>` and `Set<T>` are persistent balanced (AVL) trees ordered by key,
// so a copy with one more entry shares all but one path with the original,
// and keys come out in order. Nodes are shared between maps and counted like
// any object. A set is a map whose values take no room.

// The key and value types of a map's nodes, one pair for each pair of
// types (`map_types`), so a node keeps one pointer for both.
typedef struct MapTypes {
    const TypeInfo *key_type;
    const TypeInfo *value_type;
} MapTypes;

// A node is laid out so that what a lookup reads at each step (both
// children, the key's summary and the key itself, at most 8 bytes for every
// key type) is 32 bytes in a row, so it rarely spans two cache lines.
typedef struct MapNode {
    Object header;
    const MapTypes *types;
    int16_t height;
    // For string keys: `key_word` is 8 bytes of the key from byte
    // `key_skip`, and `key_length` its length (at most
    // UINT32_MAX, enough to compare with keys of up to `key_skip` + 8
    // bytes); see `compare_to_node`. A lookup rarely has to read the key
    // itself. For class keys, see `packed_key`.
    uint16_t key_skip;
    uint32_t key_length;
    struct MapNode *left;
    struct MapNode *right;
    uint64_t key_word;
    // The key, then the value at `value_offset`.
    _Alignas(8) char entry[];
} MapNode;

// An AVL tree of n nodes is at most 1.45 log2(n + 2) high, so a path never
// has more nodes than this in any tree that fits in memory.
#define MAP_PATH_LIMIT 96

typedef struct Map {
    Object header;
    const TypeInfo *key_type;
    const TypeInfo *value_type;
    const MapTypes *types;
    CompareFunction compare;
    MapNode *root;
    int64_t length;
    // Changes whenever the tree may have changed in place or had nodes
    // shared with another map (`restamp`): a lookup's `last_found` is
    // still good while the stamp it read stays. Never the same for two
    // maps, so a new map at the address of a freed one is told apart.
    _Atomic uint64_t stamp;
} Map;

// Read by the lookups the compiler generates for class keys, which mirror
// `Object`, `Map` and `MapNode` field by field (src/codegen/library.rs,
// `class_find_function`): a change to these structs goes there too.
_Static_assert(offsetof(Map, root) == sizeof(Object) + 4 * sizeof(void *), "Map changed");
_Static_assert(offsetof(Map, stamp) == offsetof(Map, length) + 8, "Map changed");
_Static_assert(offsetof(MapNode, left) == sizeof(Object) + sizeof(void *) + 8, "MapNode changed");
_Static_assert(offsetof(MapNode, entry) == offsetof(MapNode, key_word) + 8, "MapNode changed");

// Stamps: each thread hands out its own block of numbers, so no stamp is
// given twice and making one takes no atomic step.
#define STAMP_BLOCK_BITS 40
static _Atomic uint64_t stamp_blocks;
static _Thread_local uint64_t next_stamp;

static inline uint64_t fresh_stamp(void) {
    if (__builtin_expect((next_stamp & ((UINT64_C(1) << STAMP_BLOCK_BITS) - 1)) == 0, 0)) {
        next_stamp =
            (atomic_fetch_add_explicit(&stamp_blocks, 1, memory_order_relaxed) + 1)
            << STAMP_BLOCK_BITS;
        next_stamp++;
    }
    return next_stamp++;
}

// Gives `map` a new stamp, after a change to its tree or after its nodes
// were shared: a release store, so that a lookup reading the new stamp
// (acquire) sees the counts the sharing raised.
static inline void restamp(Map *map) {
    atomic_store_explicit(&map->stamp, fresh_stamp(), memory_order_release);
}

static const TypeInfo no_value = {0};

static inline int64_t value_offset(const TypeInfo *key_type) {
    return (key_type->size + 7) / 8 * 8;
}

static inline int64_t entry_size(const TypeInfo *key_type, const TypeInfo *value_type) {
    return value_offset(key_type) + value_type->size;
}

static void retain_entry(const TypeInfo *key_type, const TypeInfo *value_type, char *entry) {
    retain_element(key_type, entry);
    if (value_type->size > 0) {
        retain_element(value_type, entry + value_offset(key_type));
    }
}

static void release_entry(const TypeInfo *key_type, const TypeInfo *value_type, char *entry) {
    if (key_type->release != NULL) {
        key_type->release(entry);
    }
    if (value_type->size > 0 && value_type->release != NULL) {
        value_type->release(entry + value_offset(key_type));
    }
}

static const MapTypes no_types = {&no_value, &no_value};

// Pairs of types handed out by `map_types`: read without a lock, added under
// one. A program has a fixed number of map types, so the table never fills
// in practice; past that, maps get a pair of their own that is never freed.
#define MAP_TYPE_SLOTS 1024
static struct {
    MapTypes types;
    _Atomic bool ready;
} map_type_table[MAP_TYPE_SLOTS];
static pthread_mutex_t map_type_lock = PTHREAD_MUTEX_INITIALIZER;

static const MapTypes *map_types(const TypeInfo *key_type, const TypeInfo *value_type) {
    uint64_t hash = ((uint64_t)(uintptr_t)key_type * 0x9E3779B97F4A7C15u) ^
                    ((uint64_t)(uintptr_t)value_type * 0xC2B2AE3D27D4EB4Fu);
    size_t start = (size_t)(hash >> 40) % MAP_TYPE_SLOTS;
    for (int pass = 0; pass < 2; pass++) {
        if (pass == 1) {
            pthread_mutex_lock(&map_type_lock);
        }
        for (size_t step = 0; step < MAP_TYPE_SLOTS; step++) {
            size_t index = (start + step) % MAP_TYPE_SLOTS;
            if (!atomic_load_explicit(&map_type_table[index].ready, memory_order_acquire)) {
                if (pass == 0) {
                    break;
                }
                map_type_table[index].types.key_type = key_type;
                map_type_table[index].types.value_type = value_type;
                atomic_store_explicit(&map_type_table[index].ready, true, memory_order_release);
                pthread_mutex_unlock(&map_type_lock);
                return &map_type_table[index].types;
            }
            const MapTypes *types = &map_type_table[index].types;
            if (types->key_type == key_type && types->value_type == value_type) {
                if (pass == 1) {
                    pthread_mutex_unlock(&map_type_lock);
                }
                return types;
            }
        }
    }
    pthread_mutex_unlock(&map_type_lock);
    MapTypes *types = malloc(sizeof(MapTypes));
    if (types == NULL) {
        out_of_memory();
    }
    types->key_type = key_type;
    types->value_type = value_type;
    return types;
}

static void map_node_drop(Object *object) {
    MapNode *node = (MapNode *)object;
    release_entry(node->types->key_type, node->types->value_type, node->entry);
    destrier_release(node->left);
    destrier_release(node->right);
}

static void map_drop(Object *object) {
    destrier_release(((Map *)object)->root);
}

static inline int64_t node_height(const MapNode *node) {
    return node == NULL ? 0 : (int64_t)node->height;
}

// The map's key order, without a call for the usual key types.
static inline int64_t compare_keys(const Map *map, const void *left, const void *right) {
    if (map->compare == destrier_compare_string) {
        return string_order(*(String *const *)left, *(String *const *)right);
    }
    if (map->compare == destrier_compare_int) {
        int64_t a = *(const int64_t *)left;
        int64_t b = *(const int64_t *)right;
        if (is_small(a) && is_small(b)) {
            return a < b ? -1 : (a > b ? 1 : 0);
        }
    }
    return map->compare((void *)left, (void *)right);
}

// Class keys that `compare` orders by `Int` fields (`TypeInfo.first`): a node
// keeps those fields as one number in `key_word`, in the same order, with
// `key_length` 1, so that a step down the tree reads neither the key nor
// calls `compare`. Two fields fit when each takes 32 bits at most; a key that
// does not fit has `key_length` 0, and is compared as any other. False when
// the key does not fit.
static inline bool packed_key(const TypeInfo *type, const void *key, uint64_t *word) {
    const char *object = *(const char *const *)key;
    int64_t first = *(const int64_t *)(object + type->first);
    if (!is_small(first)) {
        return false;
    }
    if (type->second == 0) {
        *word = (uint64_t)first ^ ((uint64_t)1 << 63);
        return true;
    }
    int64_t second = *(const int64_t *)(object + type->second);
    if (!is_small(second) || first >> 32 != first >> 63 || second >> 32 != second >> 63) {
        return false;
    }
    *word = ((uint64_t)((uint32_t)(first >> 1) ^ UINT32_C(0x80000000)) << 32) |
            ((uint32_t)(second >> 1) ^ UINT32_C(0x80000000));
    return true;
}

// `packed_key` for the lookups the compiler generates.
int64_t destrier_packed_key(const TypeInfo *type, const void *key, uint64_t *word) {
    return packed_key(type, key, word);
}

// String keys are ordered by their bytes (`string_order`). Each node keeps
// 8 bytes of its key as a big-endian number, padded with zeros, and the
// key's length, so most steps down the tree compare two numbers and never
// read the node's key string, which is the cache miss that made lookups
// slow. The order is unchanged.
//
// Which 8 bytes: keys often share a long start ("customer_name",
// "customer_email", ...), where the first 8 bytes tell nothing apart. A
// lookup keeps how many bytes its key shares with the nearest smaller and
// the nearest larger key it passed (`KeyProbe`): every key in the subtree
// below lies between those two, so it shares at least the smaller of the
// two counts with the key looked up. A node keeps the 8 bytes after the
// start that all keys that can reach it share (`key_skip`, the bytes its
// two bounding keys share when it was placed; 0 for keys of up to 8
// bytes, whose first 8 bytes are the whole key), so a
// lookup that knows its key shares that start compares the next 8 bytes
// at once. Rotations give the nodes they move the skip of their new
// bounds. When the lookup cannot tell (on the two edges of the tree, which
// have one bound only, or at a node a removal moved up under wider bounds),
// it compares the strings from the start it knows is shared, which is always
// right: `key_skip` only decides how fast a step is, never its answer.
static inline bool string_keys(const Map *map) {
    return map->compare == destrier_compare_string;
}

// Bytes `skip` to `skip + 8` of `text` (which has at least `skip` bytes),
// big-endian, padded with zeros.
static inline uint64_t string_word(const String *text, int64_t skip) {
    uint64_t value = 0;
    int64_t left = text->length - skip;
    if (left >= 8) {
        memcpy(&value, text->bytes + skip, 8);
    } else if (text->length >= 8) {
        // The last 8 bytes, shifted down to the `left` wanted.
        memcpy(&value, text->bytes + text->length - 8, 8);
        value = left > 0 ? value >> (8 * (8 - left)) : 0;
    } else {
        for (int64_t index = 0; index < left; index++) {
            value |= (uint64_t)(unsigned char)text->bytes[skip + index] << (8 * index);
        }
    }
    return __builtin_bswap64(value);
}

#define KEY_SKIP_LIMIT UINT16_MAX

// A string key being looked up, inserted or removed, and what the steps
// so far learnt about it.
typedef struct KeyProbe {
    const void *key;
    // Whether `word` is the key's `packed_key`.
    bool packed;
    // The key's word at `skip` (see `string_word`): steps under one node
    // mostly use the same skip, so it is worked out again only on change.
    uint64_t word;
    int64_t skip;
    // Bytes the key shares with the nearest smaller (`low`) and larger
    // (`high`) key passed on the way down; 0 while there is none.
    int64_t low;
    int64_t high;
} KeyProbe;

static inline KeyProbe key_probe(const Map *map, const void *key) {
    KeyProbe probe = {.key = key};
    if (string_keys(map)) {
        probe.word = string_word(*(String *const *)key, 0);
    } else if (map->key_type->first != 0) {
        probe.packed = packed_key(map->key_type, key, &probe.word);
    }
    return probe;
}

// The skip a node placed where `probe` ended gets: the shared start of its
// two bounding keys.
static inline uint16_t probe_skip(const KeyProbe *probe) {
    int64_t shared = probe->low < probe->high ? probe->low : probe->high;
    return (uint16_t)(shared > KEY_SKIP_LIMIT ? KEY_SKIP_LIMIT : shared);
}

// The byte order of two strings that share their first `from` bytes, and
// how many bytes they share (`*shared`).
static inline int64_t string_order_from(const String *left, const String *right, int64_t from,
                                        int64_t *shared) {
    int64_t shorter = left->length < right->length ? left->length : right->length;
    if (left == right) {
        *shared = shorter;
        return 0;
    }
    int64_t index = from;
    for (; index + 8 <= shorter; index += 8) {
        uint64_t a, b;
        memcpy(&a, left->bytes + index, 8);
        memcpy(&b, right->bytes + index, 8);
        if (a != b) {
            a = __builtin_bswap64(a);
            b = __builtin_bswap64(b);
            *shared = index + __builtin_clzll(a ^ b) / 8;
            return a < b ? -1 : 1;
        }
    }
    if (index < shorter && shorter >= 8) {
        // The last bytes: the 8 that end at `shorter`, whose start was
        // already found equal, instead of a loop over each byte.
        uint64_t a, b;
        memcpy(&a, left->bytes + shorter - 8, 8);
        memcpy(&b, right->bytes + shorter - 8, 8);
        if (a != b) {
            a = __builtin_bswap64(a);
            b = __builtin_bswap64(b);
            *shared = shorter - 8 + __builtin_clzll(a ^ b) / 8;
            return a < b ? -1 : 1;
        }
        index = shorter;
    }
    for (; index < shorter; index++) {
        unsigned char a = (unsigned char)left->bytes[index];
        unsigned char b = (unsigned char)right->bytes[index];
        if (a != b) {
            *shared = index;
            return a < b ? -1 : 1;
        }
    }
    *shared = shorter;
    return left->length < right->length ? -1 : (left->length > right->length ? 1 : 0);
}

// The place of a node in the tree: the entries of the nearest smaller and
// larger keys above it (NULL while there is none), between which every key
// below it lies.
typedef struct KeyRange {
    const char *low;
    const char *high;
} KeyRange;

static const KeyRange whole_tree = {NULL, NULL};

static inline KeyRange below_left(KeyRange range, const char *entry) {
    return (KeyRange){range.low, entry};
}

static inline KeyRange below_right(KeyRange range, const char *entry) {
    return (KeyRange){entry, range.high};
}

// The skip of the node with `entry` at `range`: the start its two bounding
// keys share. Rotations and removals move nodes to a new range, where this
// gives them the skip a new node there would get; it reads both keys, unless
// the node's key has at most 8 bytes (always skip 0).
static inline uint16_t range_skip(const Map *map, const char *entry, KeyRange range) {
    if (!string_keys(map) || range.low == NULL || range.high == NULL ||
        (*(String *const *)entry)->length <= 8) {
        return 0;
    }
    int64_t shared;
    string_order_from(*(String *const *)range.low, *(String *const *)range.high, 0, &shared);
    return (uint16_t)(shared > KEY_SKIP_LIMIT ? KEY_SKIP_LIMIT : shared);
}

static inline void set_key_summary(const Map *map, MapNode *node) {
    if (string_keys(map)) {
        const String *key = *(String *const *)node->entry;
        if (key->length <= 8) {
            node->key_skip = 0;
        }
        node->key_word = string_word(key, node->key_skip);
        node->key_length = key->length > (int64_t)UINT32_MAX ? UINT32_MAX : (uint32_t)key->length;
    } else if (map->key_type->first != 0) {
        node->key_length = packed_key(map->key_type, node->entry, &node->key_word);
    }
}

// `compare_keys(map, probe->key, node->entry)`, keeping what the step
// tells about the key in `probe`.
static inline __attribute__((always_inline)) int64_t compare_to_node(const Map *map, KeyProbe *probe,
                                                                    const MapNode *node) {
    if (!string_keys(map)) {
        if (probe->packed && node->key_length == 1) {
            if (probe->word != node->key_word) {
                return probe->word < node->key_word ? -1 : 1;
            }
            if (map->key_type->whole != 0) {
                return 0;
            }
        }
        return compare_keys(map, probe->key, node->entry);
    }
    const String *text = *(String *const *)probe->key;
    if (text->length <= 8) {
        // The first 8 bytes are the whole key: compared with those of a
        // node they decide (with the lengths when equal), and there is
        // nothing to keep for later steps, as a node placed by this key
        // gets skip 0.
        if (node->key_skip != 0) {
            return string_order(text, *(String *const *)node->entry);
        }
        if (probe->word != node->key_word) {
            return probe->word < node->key_word ? -1 : 1;
        }
        int64_t length = (int64_t)node->key_length;
        return text->length < length ? -1 : (text->length > length ? 1 : 0);
    }
    int64_t known = probe->low < probe->high ? probe->low : probe->high;
    int64_t skip = (int64_t)node->key_skip;
    int64_t order;
    int64_t shared;
    if (skip <= known) {
        if (skip != probe->skip) {
            probe->skip = skip;
            probe->word = string_word(text, skip);
        }
        uint64_t word = probe->word;
        int64_t length = (int64_t)node->key_length;
        if (word != node->key_word) {
            order = word < node->key_word ? -1 : 1;
            shared = skip + __builtin_clzll(word ^ node->key_word) / 8;
            // Padding zeros are not bytes of the key.
            int64_t shorter = text->length < length ? text->length : length;
            if (shared > shorter) {
                shared = shorter;
            }
        } else if (text->length <= skip + 8 || length <= skip + 8) {
            // The two keys share their first `skip` bytes and the next
            // bytes up to the end of the shorter one, which is the start
            // of the other: the lengths decide.
            order = text->length < length ? -1 : (text->length > length ? 1 : 0);
            shared = text->length < length ? text->length : length;
        } else {
            order = string_order_from(text, *(String *const *)node->entry, skip + 8, &shared);
        }
    } else {
        order = string_order_from(text, *(String *const *)node->entry, known, &shared);
    }
    if (order < 0) {
        probe->high = shared;
    } else if (order > 0) {
        probe->low = shared;
    }
    return order;
}

// ----- Interned keys -----
//
// A string key compares equal to itself without reading its bytes
// (`string_order` checks the pointers first), so a lookup whose key is the
// very string stored in the map skips the byte compare at the node it
// finds; for long keys that compare reads the stored key, often a cache
// miss. The program's string literals are one constant each (the compiler
// shares equal literals), and the compiler hands the long ones (more than 8
// bytes: shorter keys never read their bytes, see `compare_to_node`) to
// `destrier_intern_literals` before the script starts. A map storing a new
// long key equal to one of them stores the literal instead, and replacing
// the value of a literal key keeps the literal, so `map.get("customer_name")`
// finds its node by pointer even when the map was built from parsed or
// computed text. Equal strings cannot be told apart, so the program sees no
// change. Only new keys pay for the check (a hash of the key, skipped when
// no literal has its length).
static const String **literal_table;
static uint64_t literal_mask;
// Bit n is set when some literal has n bytes (n < 63), bit 63 for longer.
static uint64_t literal_lengths;

static inline uint64_t length_bit(int64_t length) {
    return (uint64_t)1 << (length < 63 ? length : 63);
}

static inline uint64_t text_hash(const char *bytes, int64_t length) {
    // FNV-1a.
    uint64_t hash = 14695981039346656037ULL;
    for (int64_t index = 0; index < length; index++) {
        hash = (hash ^ (unsigned char)bytes[index]) * 1099511628211ULL;
    }
    return hash;
}

void destrier_intern_literals(const String **literals, int64_t count) {
    if (count == 0) {
        return;
    }
    uint64_t size = 16;
    while (size < (uint64_t)count * 2) {
        size *= 2;
    }
    const String **table = calloc(size, sizeof(String *));
    if (table == NULL) {
        out_of_memory();
    }
    for (int64_t index = 0; index < count; index++) {
        const String *literal = literals[index];
        uint64_t slot = text_hash(literal->bytes, literal->length) & (size - 1);
        while (table[slot] != NULL) {
            slot = (slot + 1) & (size - 1);
        }
        table[slot] = literal;
        literal_lengths |= length_bit(literal->length);
    }
    literal_mask = size - 1;
    literal_table = table;
}

// The literal with these bytes, or NULL.
static const String *find_literal(const char *bytes, int64_t length) {
    if (length <= 8 || (literal_lengths & length_bit(length)) == 0) {
        return NULL;
    }
    uint64_t slot = text_hash(bytes, length) & literal_mask;
    for (const String *literal; (literal = literal_table[slot]) != NULL;
         slot = (slot + 1) & literal_mask) {
        if (literal->length == length && memcmp(literal->bytes, bytes, (size_t)length) == 0) {
            return literal;
        }
    }
    return NULL;
}

// Swaps the owned string key at the start of `entry` for the equal literal,
// if there is one.
static inline void intern_key(const Map *map, char *entry) {
    if (literal_lengths == 0 || !string_keys(map)) {
        return;
    }
    String *key = *(String **)entry;
    if (key->length <= 8 || (literal_lengths & length_bit(key->length)) == 0 ||
        atomic_load_explicit(&key->header.count, memory_order_relaxed) < 0) {
        return;
    }
    const String *literal = find_literal(key->bytes, key->length);
    if (literal != NULL) {
        destrier_release(key);
        *(const String **)entry = literal;
    }
}

// A new entry replacing the one of `node`, with the same key: when the
// stored key is a literal (interned), it stays, and the new, equal key is
// released. Short keys are never interned, and are not read here.
static inline void keep_stored_key(const Map *map, char *entry, const MapNode *node) {
    if (!string_keys(map) || node->key_length <= 8) {
        return;
    }
    String *key = *(String **)entry;
    String *kept = *(String *const *)node->entry;
    if (key != kept && atomic_load_explicit(&kept->header.count, memory_order_relaxed) < 0) {
        *(String **)entry = kept;
        destrier_release(key);
    }
}

static inline MapNode *share(MapNode *node) {
    if (node != NULL) {
        destrier_retain(node);
    }
    return node;
}

// A node over two owned subtrees, with `skip` for its key summary (see
// `compare_to_node`). The entry is copied: retained when `retain`, else its
// references move in.
static MapNode *build(const Map *map, MapNode *left, MapNode *right, const char *entry,
                      bool retain, uint16_t skip) {
    int64_t size = entry_size(map->key_type, map->value_type);
    MapNode *node = destrier_allocate((int64_t)sizeof(MapNode) + size, map_node_drop);
    node->types = map->types;
    node->left = left;
    node->right = right;
    int64_t left_height = node_height(left);
    int64_t right_height = node_height(right);
    node->height = (int16_t)(1 + (left_height > right_height ? left_height : right_height));
    node->key_skip = skip;
    node->key_length = 0;
    memcpy(node->entry, entry, (size_t)size);
    set_key_summary(map, node);
    if (retain) {
        retain_entry(map->key_type, map->value_type, node->entry);
    }
    return node;
}

// `build`, rotating when one side is more than one level taller. `skip`
// belongs to the place of the node, at `range`: the node rotated up into it
// takes it, and nodes rotated down get the skip of their new range.
static MapNode *balance(const Map *map, MapNode *left, MapNode *right, const char *entry,
                        bool retain, uint16_t skip, KeyRange range) {
    int64_t left_height = node_height(left);
    int64_t right_height = node_height(right);
    if (left_height > right_height + 1) {
        MapNode *result;
        if (node_height(left->left) >= node_height(left->right)) {
            result = build(map, share(left->left),
                           build(map, share(left->right), right, entry, retain,
                                 range_skip(map, entry, below_right(range, left->entry))),
                           left->entry, true, skip);
        } else {
            MapNode *middle = left->right;
            result = build(map,
                           build(map, share(left->left), share(middle->left), left->entry, true,
                                 range_skip(map, left->entry, below_left(range, middle->entry))),
                           build(map, share(middle->right), right, entry, retain,
                                 range_skip(map, entry, below_right(range, middle->entry))),
                           middle->entry, true, skip);
        }
        destrier_release(left);
        return result;
    }
    if (right_height > left_height + 1) {
        MapNode *result;
        if (node_height(right->right) >= node_height(right->left)) {
            result = build(map,
                           build(map, left, share(right->left), entry, retain,
                                 range_skip(map, entry, below_left(range, right->entry))),
                           share(right->right), right->entry, true, skip);
        } else {
            MapNode *middle = right->left;
            result = build(map,
                           build(map, left, share(middle->left), entry, retain,
                                 range_skip(map, entry, below_left(range, middle->entry))),
                           build(map, share(middle->right), share(right->right), right->entry,
                                 true, range_skip(map, right->entry, below_right(range, middle->entry))),
                           middle->entry, true, skip);
        }
        destrier_release(right);
        return result;
    }
    return build(map, left, right, entry, retain, skip);
}

// The tree with an owned entry added or replacing the one with its key.
static MapNode *map_insert(const Map *map, MapNode *node, char *entry, KeyProbe *probe,
                           bool *added, KeyRange range) {
    if (node == NULL) {
        *added = true;
        intern_key(map, entry);
        return build(map, NULL, NULL, entry, false, probe_skip(probe));
    }
    int64_t order = compare_to_node(map, probe, node);
    if (order < 0) {
        return balance(map,
                       map_insert(map, node->left, entry, probe, added,
                                  below_left(range, node->entry)),
                       share(node->right), node->entry, true, node->key_skip, range);
    }
    if (order > 0) {
        return balance(map, share(node->left),
                       map_insert(map, node->right, entry, probe, added,
                                  below_right(range, node->entry)),
                       node->entry, true, node->key_skip, range);
    }
    *added = false;
    keep_stored_key(map, entry, node);
    return build(map, share(node->left), share(node->right), entry, false, node->key_skip);
}

// The tree without its smallest entry, which is copied (retained) to `out`.
static MapNode *map_remove_smallest(const Map *map, MapNode *node, char *out, KeyRange range) {
    if (node->left == NULL) {
        memcpy(out, node->entry, (size_t)entry_size(map->key_type, map->value_type));
        retain_entry(map->key_type, map->value_type, out);
        return share(node->right);
    }
    return balance(map, map_remove_smallest(map, node->left, out, below_left(range, node->entry)),
                   share(node->right), node->entry, true, node->key_skip, range);
}

// The tree without the entry for `key`, which must be in it.
static MapNode *map_remove(const Map *map, MapNode *node, KeyProbe *probe, KeyRange range) {
    int64_t order = compare_to_node(map, probe, node);
    if (order < 0) {
        return balance(map, map_remove(map, node->left, probe, below_left(range, node->entry)),
                       share(node->right), node->entry, true, node->key_skip, range);
    }
    if (order > 0) {
        return balance(map, share(node->left),
                       map_remove(map, node->right, probe, below_right(range, node->entry)),
                       node->entry, true, node->key_skip, range);
    }
    if (node->left == NULL) {
        return share(node->right);
    }
    if (node->right == NULL) {
        return share(node->left);
    }
    char entry[entry_size(map->key_type, map->value_type)];
    MapNode *right = map_remove_smallest(map, node->right, entry, below_right(range, node->entry));
    // The next key takes the removed key's place, and its range.
    return balance(map, share(node->left), right, entry, false, range_skip(map, entry, range), range);
}

static Map *map_with_root(const Map *map, MapNode *root, int64_t length) {
    Map *result = destrier_allocate((int64_t)sizeof(Map), map_drop);
    result->key_type = map->key_type;
    result->value_type = map->value_type;
    result->types = map->types;
    result->compare = map->compare;
    result->root = root;
    result->length = length;
    atomic_init(&result->stamp, fresh_stamp());
    return result;
}

// Empty maps that are never freed, one per kind of map, shared by every
// `Map()`: an empty map is never changed in place (only_holder is false for
// it), so a default `aria: Map<String, String> = Map()` allocates nothing.
// A kind whose slot another kind took gets maps of its own.
#define EMPTY_MAP_SLOTS 64
static _Atomic(Map *) empty_maps[EMPTY_MAP_SLOTS];

// An empty map. `value_type` is NULL for a set.
Map *destrier_map_new(const TypeInfo *key_type, const TypeInfo *value_type,
                    CompareFunction compare) {
    if (value_type == NULL) {
        value_type = &no_value;
    }
    size_t slot = (((uintptr_t)key_type >> 4) ^ ((uintptr_t)value_type >> 3) ^
                   ((uintptr_t)compare >> 2)) %
                  EMPTY_MAP_SLOTS;
    Map *shared = atomic_load_explicit(&empty_maps[slot], memory_order_acquire);
    if (shared != NULL) {
        if (shared->key_type == key_type && shared->value_type == value_type &&
            shared->compare == compare) {
            return shared;
        }
    } else {
        Map *made = object_malloc(sizeof(Map));
        if (made == NULL) {
            out_of_memory();
        }
        atomic_init(&made->header.count, -1);
        made->header.drop = map_drop;
        made->key_type = key_type;
        made->value_type = value_type;
        made->types = map_types(key_type, value_type);
        made->compare = compare;
        made->root = NULL;
        made->length = 0;
        atomic_init(&made->stamp, 0);
        Map *expected = NULL;
        if (atomic_compare_exchange_strong_explicit(&empty_maps[slot], &expected, made,
                                                    memory_order_acq_rel,
                                                    memory_order_acquire)) {
            return made;
        }
        object_free(made);
        if (expected->key_type == key_type && expected->value_type == value_type &&
            expected->compare == compare) {
            return expected;
        }
    }
    Map *map = destrier_allocate((int64_t)sizeof(Map), map_drop);
    map->key_type = key_type;
    map->value_type = value_type == NULL ? &no_value : value_type;
    map->types = map_types(map->key_type, map->value_type);
    map->compare = compare;
    map->root = NULL;
    map->length = 0;
    atomic_init(&map->stamp, fresh_stamp());
    return map;
}

int64_t destrier_map_length(Map *map) {
    return map->length;
}

// The node where this thread's last tracked lookup found its key, when only
// its parent held each node on the way (so the map could change it in place),
// with the map's stamp then: `map.with(key, f(map.get(key)))`, the usual way
// to update a value, then replaces the value in that node without going down
// the tree again (`replace_found`), as long as the map's stamp is the same.
static _Thread_local struct {
    const Map *map;
    uint64_t stamp;
    MapNode *node;
} last_found;

// Asks the memory for the nodes two steps below `node`: a lookup waits for
// one node at each step, and the children of `node` were asked for one step
// before, so their own children can be asked for now and the waits overlap.
// It reads both children, though, the one the lookup leaves too: in a small
// map, whose nodes stay in the cache, nothing is waited for and those reads
// are only extra work (a third of the time of six literal keys read again
// and again in a map of 2,000, a sixth for Int keys in one of 2,000). So
// lookups ask ahead only in maps of `FETCH_BELOW_FROM` keys or more; the two
// kinds of loop are separate functions or inlined copies, as one loop
// testing a flag at each step compiled to slower code for both.
#define FETCH_BELOW_FROM 4096

static inline __attribute__((always_inline)) void fetch_below(const MapNode *node) {
    const MapNode *left = node->left;
    const MapNode *right = node->right;
    if (left != NULL) {
        __builtin_prefetch(left->left);
        __builtin_prefetch(left->right);
    }
    if (right != NULL) {
        __builtin_prefetch(right->left);
        __builtin_prefetch(right->right);
    }
}

// Whether `node` is held by its parent only, for a tracked lookup: false
// once any node on the way is shared. Without `owned`, nothing is read.
static inline __attribute__((always_inline)) void note_holders(const MapNode *node,
                                                               bool *owned) {
    if (owned != NULL &&
        atomic_load_explicit(&node->header.count, memory_order_relaxed) != 1) {
        *owned = false;
    }
}

// `destrier_map_find` for string keys: `compare_to_node` with its steps
// kept in locals, as lookups are most of what maps do. With `owned`, it
// also notes whether each node on the way has one holder (`note_holders`).
// `fetch`, a constant at each use, asks ahead (`fetch_below`).
static inline __attribute__((always_inline)) const MapNode *
find_string_in(const MapNode *node, const String *text, bool *owned, bool fetch) {
    uint64_t word = string_word(text, 0);
    int64_t length = text->length;
    if (length <= 8) {
        while (node != NULL) {
            note_holders(node, owned);
            if (fetch) {
                fetch_below(node);
            }
            int64_t order;
            if (__builtin_expect(node->key_skip != 0, 0)) {
                order = string_order(text, *(String *const *)node->entry);
            } else if (word != node->key_word) {
                order = word < node->key_word ? -1 : 1;
            } else {
                int64_t other = (int64_t)node->key_length;
                order = length < other ? -1 : (length > other ? 1 : 0);
            }
            if (order == 0) {
                return node;
            }
            node = order < 0 ? node->left : node->right;
        }
        return NULL;
    }
    int64_t low = 0;
    int64_t high = 0;
    int64_t word_skip = 0;
    while (node != NULL) {
        note_holders(node, owned);
        if (fetch) {
            fetch_below(node);
        }
        int64_t known = low < high ? low : high;
        int64_t skip = (int64_t)node->key_skip;
        int64_t other = (int64_t)node->key_length;
        int64_t order;
        int64_t shared;
        if (__builtin_expect(skip <= known, 1)) {
            if (skip != word_skip) {
                word_skip = skip;
                word = string_word(text, skip);
            }
            uint64_t stored = node->key_word;
            if (word != stored) {
                order = word < stored ? -1 : 1;
                shared = skip + __builtin_clzll(word ^ stored) / 8;
                // Padding zeros are not bytes of either key.
                shared = shared < other ? shared : other;
                shared = shared < length ? shared : length;
            } else if (other <= skip + 8 || length <= skip + 8) {
                order = length < other ? -1 : (length > other ? 1 : 0);
                shared = length < other ? length : other;
            } else {
                order = string_order_from(text, *(String *const *)node->entry, skip + 8, &shared);
            }
        } else {
            order = string_order_from(text, *(String *const *)node->entry, known, &shared);
        }
        if (order == 0) {
            return node;
        }
        if (order < 0) {
            high = shared;
            node = node->left;
        } else {
            low = shared;
            node = node->right;
        }
    }
    return NULL;
}

// `destrier_map_find` for keys that are not strings (`owned` and `fetch` as
// in `find_string_in`).
static inline __attribute__((always_inline)) const MapNode *
find_other_in(const Map *map, const MapNode *node, const void *key, bool *owned, bool fetch) {
    KeyProbe probe = key_probe(map, key);
    while (node != NULL) {
        note_holders(node, owned);
        if (fetch) {
            fetch_below(node);
        }
        int64_t order = compare_to_node(map, &probe, node);
        if (order == 0) {
            return node;
        }
        node = order < 0 ? node->left : node->right;
    }
    return NULL;
}

// `find_string_in` for a plain lookup, in functions of their own (inlined in
// `destrier_map_find`, its loop compiled to slower code): without asking
// ahead for small maps, with it for big ones (`FETCH_BELOW_FROM`).
static __attribute__((noinline)) const MapNode *find_string_near(const MapNode *node,
                                                                 const String *text) {
    return find_string_in(node, text, NULL, false);
}

static __attribute__((noinline)) const MapNode *find_string_far(const MapNode *node,
                                                                const String *text) {
    return find_string_in(node, text, NULL, true);
}

// `find_other_in` for a plain lookup, the same way.
static __attribute__((noinline)) const MapNode *find_other_near(const Map *map, const void *key) {
    return find_other_in(map, map->root, key, NULL, false);
}

static __attribute__((noinline)) const MapNode *find_other_far(const Map *map, const void *key) {
    return find_other_in(map, map->root, key, NULL, true);
}

// The value slot for `key` (borrowed) inside the map, or NULL.
void *destrier_map_find(Map *map, void *key) {
    if (string_keys(map)) {
        const String *text = *(String *const *)key;
        const MapNode *found = map->length >= FETCH_BELOW_FROM ? find_string_far(map->root, text)
                                                               : find_string_near(map->root, text);
        return found == NULL ? NULL : (void *)(found->entry + value_offset(map->key_type));
    }
    const MapNode *found = map->length >= FETCH_BELOW_FROM ? find_other_far(map, key)
                                                           : find_other_near(map, key);
    return found == NULL ? NULL : (void *)(found->entry + value_offset(map->key_type));
}

// `destrier_map_find` that also keeps where it found the key, for a
// `with` of the same key right after it. The compiler calls it for a `get`
// inside the arguments of a `with` (`counts.with(key, (counts.get(key) ??
// 0) + 1)`). The lookup notes whether each node on the way has one holder,
// so the `with` can change the found node without going down again.
void *destrier_map_find_tracked(Map *map, void *key) {
    // Read before the counts: a map sharing its nodes after this read
    // changes the stamp, and one that did before it raised the counts
    // read below (see `restamp`).
    uint64_t stamp = atomic_load_explicit(&map->stamp, memory_order_acquire);
    bool owned = true;
    const MapNode *found;
    if (string_keys(map)) {
        const String *text = *(String *const *)key;
        found = map->length >= FETCH_BELOW_FROM ? find_string_in(map->root, text, &owned, true)
                                                : find_string_in(map->root, text, &owned, false);
    } else {
        found = map->length >= FETCH_BELOW_FROM
                    ? find_other_in(map, map->root, key, &owned, true)
                    : find_other_in(map, map->root, key, &owned, false);
    }
    if (found == NULL) {
        last_found.map = NULL;
        return NULL;
    }
    last_found.map = owned ? map : NULL;
    last_found.stamp = stamp;
    last_found.node = (MapNode *)found;
    return (void *)(found->entry + value_offset(map->key_type));
}

// The end of a tracked lookup generated for class keys (src/codegen/library.rs,
// `class_find_function`), which goes down the tree itself with the class's
// `compare` inlined: the value slot of `node` (NULL when not found), kept as
// `destrier_map_find_tracked` keeps it. `stamp` is the map's stamp read
// before the lookup, `owned` whether each node on the way had one holder.
void *destrier_map_found(Map *map, MapNode *node, uint64_t stamp, bool owned) {
    if (node == NULL) {
        last_found.map = NULL;
        return NULL;
    }
    last_found.map = owned ? map : NULL;
    last_found.stamp = stamp;
    last_found.node = node;
    return node->entry + value_offset(map->key_type);
}

// A copy with `key` set to `value`; both are owned and move in. `value` is
// ignored for a set.
Map *destrier_map_with(Map *map, void *key, void *value) {
    char entry[entry_size(map->key_type, map->value_type)];
    memcpy(entry, key, (size_t)map->key_type->size);
    if (map->value_type->size > 0) {
        memcpy(entry + value_offset(map->key_type), value, (size_t)map->value_type->size);
    }
    bool added = false;
    KeyProbe probe = key_probe(map, entry);
    MapNode *root = map_insert(map, map->root, entry, &probe, &added, whole_tree);
    if (map->root != NULL) {
        // Its nodes are now shared with the new map.
        restamp(map);
    }
    return map_with_root(map, root, map->length + (added ? 1 : 0));
}

// A copy without `key` (borrowed); the same map when it is not there.
Map *destrier_map_without(Map *map, void *key) {
    if (destrier_map_find(map, key) == NULL) {
        destrier_retain(map);
        return map;
    }
    KeyProbe probe = key_probe(map, key);
    MapNode *root = map_remove(map, map->root, &probe, whole_tree);
    // Its nodes are now shared with the new map.
    restamp(map);
    return map_with_root(map, root, map->length - 1);
}

// ----- Maps changed in place --------------------------------------------------
//
// A map that nothing else holds (its count is 1) can be changed in place:
// no other value can see it, so the program cannot tell (spec-questions item
// 77, like `List.append` in item 74). Going down from the root, each node on
// the path is used as it is when its count is 1 too, and copied otherwise
// (`own_node`), so a tree that shares nodes with another map is never
// changed under it. The compiler hands over the receiver's reference only
// when a binding reads it for the last time (src/codegen/reuse.rs).

static inline bool only_holder(const void *value) {
    return atomic_load_explicit(&((const Object *)value)->count, memory_order_acquire) == 1;
}

// An owned node that only its parent holds: the node itself, or a copy that
// takes over the reference.
static MapNode *own_node(const Map *map, MapNode *node) {
    if (only_holder(node)) {
        return node;
    }
    MapNode *copy =
        build(map, share(node->left), share(node->right), node->entry, true, node->key_skip);
    destrier_release(node);
    return copy;
}

static inline void set_height(MapNode *node) {
    int64_t left = node_height(node->left);
    int64_t right = node_height(node->right);
    node->height = (int16_t)(1 + (left > right ? left : right));
}

// Gives a node only its parent holds the skip of a new place (see
// `balance`). Keys of up to 8 bytes (and keys that are not strings, whose
// `key_length` is 0) keep skip 0.
static inline void move_skip(const Map *map, MapNode *node, uint16_t skip) {
    if (node->key_length > 8 && node->key_skip != skip) {
        node->key_skip = skip;
        set_key_summary(map, node);
    }
}

// `move_skip` to the skip of a new range.
static inline void move_range(const Map *map, MapNode *node, KeyRange range) {
    if (node->key_length > 8) {
        move_skip(map, node, range_skip(map, node->entry, range));
    }
}

// A node only its parent holds, at `range`, whose children changed,
// rotated in place when one side is more than one level taller.
static MapNode *rebalance_owned(const Map *map, MapNode *node, KeyRange range) {
    int64_t left_height = node_height(node->left);
    int64_t right_height = node_height(node->right);
    uint16_t skip = node->key_skip;
    if (left_height > right_height + 1) {
        MapNode *left = own_node(map, node->left);
        if (node_height(left->left) < node_height(left->right)) {
            MapNode *middle = own_node(map, left->right);
            left->right = middle->left;
            set_height(left);
            move_range(map, left, below_left(range, middle->entry));
            middle->left = left;
            left = middle;
        }
        node->left = left->right;
        set_height(node);
        move_range(map, node, below_right(range, left->entry));
        left->right = node;
        set_height(left);
        move_skip(map, left, skip);
        return left;
    }
    if (right_height > left_height + 1) {
        MapNode *right = own_node(map, node->right);
        if (node_height(right->right) < node_height(right->left)) {
            MapNode *middle = own_node(map, right->left);
            right->left = middle->right;
            set_height(right);
            move_range(map, right, below_right(range, middle->entry));
            middle->right = right;
            right = middle;
        }
        node->right = right->left;
        set_height(node);
        move_range(map, node, below_left(range, right->entry));
        right->left = node;
        set_height(right);
        move_skip(map, right, skip);
        return right;
    }
    set_height(node);
    return node;
}

// `map_insert` on an owned subtree that only its parent holds.
static MapNode *map_insert_owned(const Map *map, MapNode *node, char *entry, KeyProbe *probe,
                                 bool *added, KeyRange range) {
    if (node == NULL) {
        *added = true;
        intern_key(map, entry);
        return build(map, NULL, NULL, entry, false, probe_skip(probe));
    }
    node = own_node(map, node);
    int64_t order = compare_to_node(map, probe, node);
    if (order < 0) {
        node->left =
            map_insert_owned(map, node->left, entry, probe, added, below_left(range, node->entry));
    } else if (order > 0) {
        node->right = map_insert_owned(map, node->right, entry, probe, added,
                                       below_right(range, node->entry));
    } else {
        *added = false;
        keep_stored_key(map, entry, node);
        release_entry(map->key_type, map->value_type, node->entry);
        memcpy(node->entry, entry, (size_t)entry_size(map->key_type, map->value_type));
        return node;
    }
    // A replaced value leaves every height as it was: no need to read the
    // children of each node on the path again.
    return *added ? rebalance_owned(map, node, range) : node;
}

// The smallest entry moved out to `out`, and the subtree without it.
static MapNode *map_remove_smallest_owned(const Map *map, MapNode *node, char *out,
                                          KeyRange range) {
    node = own_node(map, node);
    if (node->left == NULL) {
        MapNode *right = node->right;
        memcpy(out, node->entry, (size_t)entry_size(map->key_type, map->value_type));
        node->right = NULL;
        // The entry moved out: free the node without releasing it.
        node->types = &no_types;
        destrier_release(node);
        return right;
    }
    node->left = map_remove_smallest_owned(map, node->left, out, below_left(range, node->entry));
    return rebalance_owned(map, node, range);
}

// `map_remove` on an owned subtree that only its parent holds.
static MapNode *map_remove_owned(const Map *map, MapNode *node, KeyProbe *probe, KeyRange range) {
    node = own_node(map, node);
    int64_t order = compare_to_node(map, probe, node);
    if (order < 0) {
        node->left = map_remove_owned(map, node->left, probe, below_left(range, node->entry));
        return rebalance_owned(map, node, range);
    }
    if (order > 0) {
        node->right = map_remove_owned(map, node->right, probe, below_right(range, node->entry));
        return rebalance_owned(map, node, range);
    }
    if (node->left == NULL || node->right == NULL) {
        MapNode *child = node->left == NULL ? node->right : node->left;
        node->left = NULL;
        node->right = NULL;
        destrier_release(node);
        return child;
    }
    release_entry(map->key_type, map->value_type, node->entry);
    // The next key moves into the entry; the rotations on the way back up
    // run after it did, so they read it as the bound of the right side.
    node->right =
        map_remove_smallest_owned(map, node->right, node->entry, below_right(range, node->entry));
    set_key_summary(map, node);
    return rebalance_owned(map, node, range);
}

// Replaces the entry of the key the thread's last tracked lookup found in
// `map` (which only the caller holds), when the map's stamp is the one that
// lookup read (nothing changed the tree or shared its nodes since, and the
// map is the same, not a new one at the same address) and the node's key is
// equal to the new key; false, changing nothing, otherwise.
static bool replace_found(Map *map, char *entry, const KeyProbe *probe) {
    if (last_found.map != map) {
        return false;
    }
    last_found.map = NULL;
    if (atomic_load_explicit(&map->stamp, memory_order_relaxed) != last_found.stamp) {
        return false;
    }
    MapNode *node = last_found.node;
    // A copy: what this step learns is not about the place the key's
    // insert goes down to.
    KeyProbe fresh = *probe;
    if (compare_to_node(map, &fresh, node) != 0) {
        return false;
    }
    keep_stored_key(map, entry, node);
    release_entry(map->key_type, map->value_type, node->entry);
    memcpy(node->entry, entry, (size_t)entry_size(map->key_type, map->value_type));
    return true;
}

// `destrier_map_with` that takes over the reference to `map`, and changes it
// in place when nothing else holds it.
Map *destrier_map_with_owned(Map *map, void *key, void *value) {
    if (!only_holder(map)) {
        Map *copy = destrier_map_with(map, key, value);
        destrier_release(map);
        return copy;
    }
    char entry[entry_size(map->key_type, map->value_type)];
    memcpy(entry, key, (size_t)map->key_type->size);
    if (map->value_type->size > 0) {
        memcpy(entry + value_offset(map->key_type), value, (size_t)map->value_type->size);
    }
    KeyProbe probe = key_probe(map, entry);
    if (!replace_found(map, entry, &probe)) {
        bool added = false;
        map->root = map_insert_owned(map, map->root, entry, &probe, &added, whole_tree);
        map->length += added ? 1 : 0;
    }
    restamp(map);
    return map;
}

// `destrier_map_without` that takes over the reference to `map`.
Map *destrier_map_without_owned(Map *map, void *key) {
    if (!only_holder(map) || destrier_map_find(map, key) == NULL) {
        Map *result = destrier_map_without(map, key);
        destrier_release(map);
        return result;
    }
    KeyProbe probe = key_probe(map, key);
    map->root = map_remove_owned(map, map->root, &probe, whole_tree);
    map->length--;
    restamp(map);
    return map;
}

static void collect_entries(const Map *map, const MapNode *node, List *list, bool keys) {
    if (node == NULL) {
        return;
    }
    collect_entries(map, node->left, list, keys);
    const TypeInfo *type = keys ? map->key_type : map->value_type;
    const char *source = keys ? node->entry : node->entry + value_offset(map->key_type);
    char *slot = list->data + list->length * type->size;
    memcpy(slot, source, (size_t)type->size);
    retain_element(type, slot);
    list->length++;
    collect_entries(map, node->right, list, keys);
}

// The keys (or values) in key order.
List *destrier_map_list(Map *map, int64_t keys) {
    const TypeInfo *type = keys ? map->key_type : map->value_type;
    List *list = destrier_list_new(type, map->length);
    list->length = 0;
    collect_entries(map, map->root, list, keys != 0);
    return list;
}

typedef void (*EntryBuilder)(void *key, void *value, void *out);

static void collect_pairs(const Map *map, const MapNode *node, List *list, EntryBuilder build) {
    while (node != NULL) {
        collect_pairs(map, node->left, list, build);
        char key[map->key_type->size > 0 ? map->key_type->size : 1];
        char value[map->value_type->size > 0 ? map->value_type->size : 1];
        memcpy(key, node->entry, (size_t)map->key_type->size);
        memcpy(value, node->entry + value_offset(map->key_type), (size_t)map->value_type->size);
        retain_entry(map->key_type, map->value_type, (char *)node->entry);
        build(key, value, list->data + list->length * list->element->size);
        list->length++;
        node = node->right;
    }
}

// The entries as pairs in key order, in one walk of the tree: `build` makes
// a pair from an owned key and value.
List *destrier_map_entries(Map *map, const TypeInfo *pair_type, EntryBuilder build) {
    List *list = destrier_list_new(pair_type, map->length);
    list->length = 0;
    collect_pairs(map, map->root, list, build);
    return list;
}

// ----- Walking a map in a loop ------------------------------------------------
//
// `for entry in map` walks the tree in key order without first making a list
// of its entries: the cursor holds the map (so its nodes stay alive) and the
// path still to visit (at most `MAP_PATH_LIMIT` nodes).

typedef struct MapCursor {
    Object header;
    Map *map;
    int64_t depth;
    const MapNode *path[MAP_PATH_LIMIT];
} MapCursor;

static void map_cursor_drop(Object *object) {
    destrier_release(((MapCursor *)object)->map);
}

static inline void cursor_descend(MapCursor *cursor, const MapNode *node) {
    while (node != NULL) {
        cursor->path[cursor->depth++] = node;
        node = node->left;
    }
}

// A cursor before the first entry of `map` (borrowed).
MapCursor *destrier_map_cursor(Map *map) {
    MapCursor *cursor = destrier_allocate((int64_t)sizeof(MapCursor), map_cursor_drop);
    destrier_retain(map);
    cursor->map = map;
    cursor->depth = 0;
    cursor_descend(cursor, map->root);
    return cursor;
}

// Whether each key of a map is a pointer to an object, not a number in it.
static inline bool map_holds_objects(const Map *map) {
    return map->key_type->size == (int64_t)sizeof(void *) &&
           map->key_type->retain == destrier_retain_slot;
}

// The next entry as a pair built into `out` (key and value retained for
// it), or false after the last one.
bool destrier_map_cursor_next(MapCursor *cursor, EntryBuilder build, void *out) {
    if (cursor->depth == 0) {
        return false;
    }
    const MapNode *node = cursor->path[--cursor->depth];
    cursor_descend(cursor, node->right);
    if (cursor->depth > 0) {
        // What the next steps read first: the node after this one, the start
        // of its right side, and its key, whose references are counted.
        const MapNode *next = cursor->path[cursor->depth - 1];
        __builtin_prefetch(next->right);
        if (map_holds_objects(cursor->map)) {
            __builtin_prefetch(*(void *const *)next->entry, 1);
        }
    }
    const Map *map = cursor->map;
    char key[map->key_type->size > 0 ? map->key_type->size : 1];
    char value[map->value_type->size > 0 ? map->value_type->size : 1];
    memcpy(key, node->entry, (size_t)map->key_type->size);
    memcpy(value, node->entry + value_offset(map->key_type), (size_t)map->value_type->size);
    retain_entry(map->key_type, map->value_type, (char *)node->entry);
    build(key, value, out);
    return true;
}

// The entries of a tree in key order, into `out` (pointers to the entries).
static void map_entry_pointers(const MapNode *node, char **out, int64_t *count) {
    if (node == NULL) {
        return;
    }
    map_entry_pointers(node->left, out, count);
    out[(*count)++] = (char *)node->entry;
    map_entry_pointers(node->right, out, count);
}

// `==` on two maps or sets (borrowed): the same keys, and equal values for
// the same key (`equal` is NULL for a set). Two maps sharing their tree are
// equal at once.
bool destrier_map_equal(Map *left, Map *right, EqualFunction equal) {
    if (left->length != right->length) {
        return false;
    }
    if (left->root == right->root) {
        return true;
    }
    char **entries = malloc(sizeof(char *) * (size_t)(2 * left->length + 1));
    int64_t left_count = 0;
    int64_t right_count = 0;
    map_entry_pointers(left->root, entries, &left_count);
    map_entry_pointers(right->root, entries + left->length, &right_count);
    bool same = true;
    int64_t offset = value_offset(left->key_type);
    for (int64_t index = 0; index < left->length && same; index++) {
        char *a = entries[index];
        char *b = entries[left->length + index];
        if (compare_keys(left, a, b) != 0) {
            same = false;
        } else if (equal != NULL && !equal(a + offset, b + offset)) {
            same = false;
        }
    }
    free(entries);
    return same;
}

// ----- Library: showing lists, maps and sets as text -------------------------

// Text for one borrowed item, generated by the compiler for each item type.
typedef String *(*TextFunction)(void *slot);

static void buffer_add_text(Buffer *buffer, String *text) {
    buffer_add(buffer, text->bytes, (size_t)text->length);
    destrier_release(text);
}

static String *buffer_finish(Buffer *buffer) {
    String *text = destrier_string_new(buffer->bytes == NULL ? "" : buffer->bytes,
                                     (int64_t)buffer->length);
    free(buffer->bytes);
    return text;
}

// A string as it is written in Destrier source: quoted, with escapes.
String *destrier_string_quote(String *string) {
    Buffer buffer = {0};
    buffer_add(&buffer, "\"", 1);
    for (int64_t index = 0; index < string->length; index++) {
        char character = string->bytes[index];
        switch (character) {
        case '"': buffer_add(&buffer, "\\\"", 2); break;
        case '\\': buffer_add(&buffer, "\\\\", 2); break;
        case '\n': buffer_add(&buffer, "\\n", 2); break;
        case '\t': buffer_add(&buffer, "\\t", 2); break;
        case '{': buffer_add(&buffer, "\\{", 2); break;
        default: buffer_add(&buffer, &character, 1); break;
        }
    }
    buffer_add(&buffer, "\"", 1);
    return buffer_finish(&buffer);
}

// `[1, 2, 3]`.
String *destrier_list_text(List *list, TextFunction item_text) {
    Buffer buffer = {0};
    buffer_add(&buffer, "[", 1);
    for (int64_t index = 0; index < list->length; index++) {
        if (index > 0) {
            buffer_add(&buffer, ", ", 2);
        }
        buffer_add_text(&buffer, item_text(list->data + index * list->element->size));
    }
    buffer_add(&buffer, "]", 1);
    return buffer_finish(&buffer);
}

static void map_text_entries(const Map *map, const MapNode *node, Buffer *buffer, bool *first,
                             TextFunction key_text, TextFunction value_text) {
    if (node == NULL) {
        return;
    }
    map_text_entries(map, node->left, buffer, first, key_text, value_text);
    if (!*first) {
        buffer_add(buffer, ", ", 2);
    }
    *first = false;
    buffer_add_text(buffer, key_text((void *)node->entry));
    if (value_text != NULL) {
        buffer_add(buffer, " -> ", 4);
        buffer_add_text(buffer,
                        value_text((void *)(node->entry + value_offset(map->key_type))));
    }
    map_text_entries(map, node->right, buffer, first, key_text, value_text);
}

// `Map("a" -> 1, "b" -> 2)`, or `Set(1, 2)` without a value function.
String *destrier_map_text(Map *map, TextFunction key_text, TextFunction value_text) {
    Buffer buffer = {0};
    if (value_text != NULL) {
        buffer_add(&buffer, "Map(", 4);
    } else {
        buffer_add(&buffer, "Set(", 4);
    }
    bool first = true;
    map_text_entries(map, map->root, &buffer, &first, key_text, value_text);
    buffer_add(&buffer, ")", 1);
    return buffer_finish(&buffer);
}

static Map *insert_all(Map *map, const MapNode *node) {
    if (node == NULL) {
        return map;
    }
    map = insert_all(map, node->left);
    char entry[entry_size(map->key_type, map->value_type)];
    memcpy(entry, node->entry, sizeof entry);
    retain_entry(map->key_type, map->value_type, entry);
    map = destrier_map_with_owned(map, entry, entry + value_offset(map->key_type));
    return insert_all(map, node->right);
}

// `map` with every entry of `other`, whose values win.
Map *destrier_map_with_all(Map *map, Map *other) {
    destrier_retain(map);
    return insert_all(map, other->root);
}

static Map *keep_entries(Map *map, const Map *source, const MapNode *node, Map *other,
                         bool in_other) {
    if (node == NULL) {
        return map;
    }
    map = keep_entries(map, source, node->left, other, in_other);
    if ((destrier_map_find(other, (void *)node->entry) != NULL) == in_other) {
        char entry[entry_size(source->key_type, source->value_type)];
        memcpy(entry, node->entry, sizeof entry);
        retain_entry(source->key_type, source->value_type, entry);
        map = destrier_map_with_owned(map, entry, entry + value_offset(source->key_type));
    }
    return keep_entries(map, source, node->right, other, in_other);
}

// The entries of `map` whose keys are (`in_other`) or are not in `other`.
Map *destrier_map_filter_keys(Map *map, Map *other, int64_t in_other) {
    Map *empty = destrier_map_new(map->key_type, map->value_type, map->compare);
    return keep_entries(empty, map, map->root, other, in_other != 0);
}

typedef void (*PairBuilder)(void *first, void *second, void *out);
typedef void (*PairSplitter)(void *pair, void *key, void *value);

// Pairs of the items at the same positions, as long as the shorter list.
List *destrier_list_zip(List *first, List *second, const TypeInfo *pair_type, PairBuilder build) {
    int64_t length = first->length < second->length ? first->length : second->length;
    List *pairs = destrier_list_new(pair_type, length);
    for (int64_t index = 0; index < length; index++) {
        char left[first->element->size > 0 ? first->element->size : 1];
        char right[second->element->size > 0 ? second->element->size : 1];
        memcpy(left, element_at(first, index), (size_t)first->element->size);
        memcpy(right, element_at(second, index), (size_t)second->element->size);
        retain_element(first->element, left);
        retain_element(second->element, right);
        build(left, right, pairs->data + index * pair_type->size);
    }
    return pairs;
}

// A list filled item by item, for a `for` expression consumed at once by
// `.to_list()` whose body may leave the function. The builder is an object
// like any other, so leaving early releases it and the items so far.
typedef struct ListBuilder {
    Object header;
    List *list;
    int64_t capacity;
} ListBuilder;

static void list_builder_drop(Object *object) {
    ListBuilder *builder = (ListBuilder *)object;
    if (builder->list != NULL) {
        destrier_release(builder->list);
    }
}

ListBuilder *destrier_list_builder_new(const TypeInfo *element) {
    ListBuilder *builder = destrier_allocate((int64_t)sizeof(ListBuilder), list_builder_drop);
    builder->capacity = 8;
    builder->list = destrier_list_new(element, builder->capacity);
    builder->list->length = 0;
    return builder;
}

// Adds an owned item.
void destrier_list_builder_add(ListBuilder *builder, void *item) {
    List *list = builder->list;
    int64_t size = list->element->size;
    if (list->length == builder->capacity) {
        builder->capacity *= 2;
        List *larger = destrier_list_new(list->element, builder->capacity);
        memcpy(larger->data, list->data, (size_t)(list->length * size));
        larger->length = list->length;
        // The items moved: the old list must not release them.
        list->length = 0;
        destrier_release(list);
        builder->list = larger;
        list = larger;
    }
    memcpy(list->data + list->length * size, item, (size_t)size);
    list->length++;
}

// The list so far, owned by the caller; the builder is left empty.
List *destrier_list_builder_finish(ListBuilder *builder) {
    List *list = builder->list;
    builder->list = NULL;
    return list;
}

// Each item with its position, as pairs built by `build` from an `Int` and
// the item.
List *destrier_list_with_index(List *list, const TypeInfo *pair_type, PairBuilder build) {
    List *pairs = destrier_list_new(pair_type, list->length);
    for (int64_t index = 0; index < list->length; index++) {
        int64_t position = small_word(index);
        char item[list->element->size > 0 ? list->element->size : 1];
        memcpy(item, element_at(list, index), (size_t)list->element->size);
        retain_element(list->element, item);
        build(&position, item, pairs->data + index * pair_type->size);
    }
    return pairs;
}

// The items that are there: `take` reads one item of `list`, and when it is
// present (or a success) stores its value, retained, at `out` and gives 1.
// With `stop_at_failure`, the first item that is not there ends the walk:
// its position is stored at `failed` and NULL comes back.
typedef int64_t (*ItemTaker)(void *item, void *out);

List *destrier_list_present(List *list, const TypeInfo *value_type, ItemTaker take,
                          int64_t stop_at_failure, int64_t *failed) {
    List *kept = destrier_list_new(value_type, list->length);
    kept->length = 0;
    for (int64_t index = 0; index < list->length; index++) {
        if (take(element_at(list, index), kept->data + kept->length * value_type->size)) {
            kept->length++;
        } else if (stop_at_failure) {
            *failed = index;
            destrier_release(&kept->header);
            return NULL;
        }
    }
    return kept;
}

// Adds every item of a list to `map` (owned): pairs split into key and value
// by `split`, or, for a set, the items themselves (`split` then turns each
// into the set's type, or is NULL when they have it).
Map *destrier_map_from_list(Map *map, List *list, PairSplitter split) {
    for (int64_t index = 0; index < list->length; index++) {
        char *slot = element_at(list, index);
        if (split != NULL) {
            char key[map->key_type->size];
            char value[map->value_type != NULL && map->value_type->size > 0 ? map->value_type->size : 1];
            split(slot, key, value);
            map = destrier_map_with_owned(map, key, value);
        } else {
            char item[map->key_type->size];
            memcpy(item, slot, (size_t)map->key_type->size);
            retain_element(map->key_type, item);
            map = destrier_map_with_owned(map, item, NULL);
        }
    }
    return map;
}

// `list.group_by(key)`: adds each item to the list of its key in `map` (owned
// and empty). Nothing else holds the map, so the lists in it grow in place.
Map *destrier_list_group_by(List *list, Closure *function, Adapter1 adapter, Map *map) {
    const TypeInfo *element = list->element;
    for (int64_t index = 0; index < list->length; index++) {
        char item[element->size > 0 ? element->size : 1];
        memcpy(item, element_at(list, index), (size_t)element->size);
        // One reference for the function, one for the group.
        retain_element(element, item);
        char key[map->key_type->size > 0 ? map->key_type->size : 1];
        adapter(function, item, key);
        retain_element(element, item);
        List **group = destrier_map_find(map, key);
        if (group != NULL) {
            *group = destrier_list_append_owned(*group, item);
            if (map->key_type->release != NULL) {
                map->key_type->release(key);
            }
        } else {
            List *first = destrier_list_new(element, 1);
            memcpy(first->data, item, (size_t)element->size);
            map = destrier_map_with_owned(map, key, &first);
        }
    }
    return map;
}

// Adds `keys[i] -> values[i]` to `map` (owned) for each index; the lists
// are borrowed. Used to copy a map into one whose values have another type
// (a map of `Cat` joined with a map of `Dog`).
Map *destrier_map_from_lists(Map *map, List *keys, List *values) {
    for (int64_t index = 0; index < keys->length; index++) {
        char key[map->key_type->size];
        char value[map->value_type->size > 0 ? map->value_type->size : 1];
        memcpy(key, element_at(keys, index), (size_t)map->key_type->size);
        retain_element(map->key_type, key);
        if (map->value_type->size > 0) {
            memcpy(value, element_at(values, index), (size_t)map->value_type->size);
            retain_element(map->value_type, value);
        }
        map = destrier_map_with_owned(map, key, value);
    }
    return map;
}

// Keys of a map: Bool compares false before true.
int64_t destrier_compare_bool(void *left, void *right) {
    bool a = *(bool *)left;
    bool b = *(bool *)right;
    return (int64_t)a - (int64_t)b;
}
