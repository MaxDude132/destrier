// Values given to C libraries, values of any type, and lists.
// Part of the runtime of every program: see runtime.c.

// ----- Foreign functions -------------------------------------------------------
//
// Functions of C libraries declared in `foreign` blocks are called through
// small C functions the compiler writes for each program (src/foreign.rs),
// which use these to turn Destrier values into C values and back. Arguments
// are borrowed; results are owned. Every call can fail (`T ! ForeignError`):
// a function that cannot convert a value stores the message in `*failure`
// and returns false.

// The C integer types, numbered as the generated code numbers them.
enum {
    FOREIGN_INT8,
    FOREIGN_INT16,
    FOREIGN_INT32,
    FOREIGN_INT64,
    FOREIGN_UINT8,
    FOREIGN_UINT16,
    FOREIGN_UINT32,
    FOREIGN_UINT64,
    FOREIGN_SIZE,
};

static const char *const foreign_integer_names[] = {
    "Int8", "Int16", "Int32", "Int64", "UInt8", "UInt16", "UInt32", "UInt64", "Size",
};

// A failure's message.
String *destrier_foreign_failure(const char *message) {
    return string_from_c(message);
}

// The message for the `errno` a C function left.
String *destrier_foreign_errno(int64_t code) {
    return string_from_c(strerror((int)code));
}

// The bits of a C integer of type `kind` holding the number `word`. A
// number the type cannot hold fails the call: cut short, it would call the
// function with another number than the one written.
bool destrier_foreign_integer(int64_t word, int64_t kind, uint64_t *out, String **failure) {
    Magnitude number;
    magnitude_of(word, &number);
    bool fits = number.length <= 2;
    uint64_t size = number.length == 0   ? 0
                    : number.length == 1 ? number.limbs[0]
                                         : ((uint64_t)number.limbs[1] << 32) | number.limbs[0];
    int bits = 64;
    bool is_signed = kind <= FOREIGN_INT64;
    switch (kind) {
    case FOREIGN_INT8: case FOREIGN_UINT8: bits = 8; break;
    case FOREIGN_INT16: case FOREIGN_UINT16: bits = 16; break;
    case FOREIGN_INT32: case FOREIGN_UINT32: bits = 32; break;
    case FOREIGN_SIZE: bits = (int)(sizeof(size_t) * 8); break;
    default: break;
    }
    if (fits && is_signed) {
        uint64_t limit = (uint64_t)1 << (bits - 1);
        fits = number.negative ? size <= limit : size < limit;
    } else if (fits) {
        fits = !number.negative || size == 0;
        if (fits && bits < 64) {
            fits = size < ((uint64_t)1 << bits);
        }
    }
    if (!fits) {
        String *text = destrier_int_to_string(word);
        char message[256];
        snprintf(message, sizeof message, "%s does not fit in a C %s", text->bytes,
                 foreign_integer_names[kind]);
        destrier_release(text);
        *failure = string_from_c(message);
        return false;
    }
    *out = number.negative ? 0 - size : size;
    return true;
}

// The `Int` for the bits of a C integer of type `kind`.
int64_t destrier_foreign_int_result(uint64_t bits, int64_t kind) {
    if (kind <= FOREIGN_INT64) {
        return destrier_int_from_i64((int64_t)bits);
    }
    if (bits <= (uint64_t)SMALL_MAX) {
        return small_word((int64_t)bits);
    }
    uint32_t limbs[2] = {(uint32_t)bits, (uint32_t)(bits >> 32)};
    return make_int(false, limbs, 2);
}

// The text of a `String` argument for C (NULL for none). Text holding a NUL
// character fails the call: C would see only the part before it.
bool destrier_foreign_text(String *string, const char **out, String **failure) {
    if (string != NULL && (int64_t)strlen(string->bytes) != string->length) {
        *failure = string_from_c("the text holds a NUL character, which C would take as its end");
        return false;
    }
    *out = string == NULL ? NULL : string->bytes;
    return true;
}

// A `String` copied from C text, or NULL for a null pointer.
String *destrier_foreign_string(const char *text) {
    return text == NULL ? NULL : string_from_c(text);
}

// The object a handle's class holds: the pointer, and the C function to give
// it to once the handle is no longer used. Laid out like a String (an empty
// one), the type the class declares for it; nothing but these functions
// reads it.
typedef struct ForeignHandle {
    Object header;
    int64_t length;
    void *_Atomic pointer;
    void (*release)(void *);
} ForeignHandle;

static void drop_foreign_handle(Object *object) {
    ForeignHandle *handle = (ForeignHandle *)object;
    void *pointer = atomic_exchange(&handle->pointer, NULL);
    if (pointer != NULL) {
        handle->release(pointer);
    }
}

// A new handle for `pointer`, or NULL for a null pointer.
ForeignHandle *destrier_foreign_handle_new(void *pointer, void (*release)(void *)) {
    if (pointer == NULL) {
        return NULL;
    }
    ForeignHandle *handle = destrier_allocate((int64_t)sizeof(ForeignHandle), drop_foreign_handle);
    handle->length = 0;
    atomic_init(&handle->pointer, pointer);
    handle->release = release;
    return handle;
}

// The pointer of a handle argument (NULL for none). A handle used after
// `close()` fails the call rather than give C a pointer it freed.
bool destrier_foreign_handle_pointer(ForeignHandle *handle, const char *name, void **out,
                                     String **failure) {
    void *pointer = handle == NULL ? NULL : atomic_load(&handle->pointer);
    if (handle != NULL && pointer == NULL) {
        char message[256];
        snprintf(message, sizeof message, "the %s was used after it was closed", name);
        *failure = string_from_c(message);
        return false;
    }
    *out = pointer;
    return true;
}

// `close()` on a handle: releases the pointer now. Closing twice does
// nothing.
void destrier_foreign_handle_close(ForeignHandle *handle) {
    void *pointer = atomic_exchange(&handle->pointer, NULL);
    if (pointer != NULL) {
        handle->release(pointer);
    }
}

// ----- Values of any type ----------------------------------------------------

// How to copy and release one value of a type, generated by the compiler for
// each type that is stored in a list or passed through a generator. `retain`
// and `release` take a pointer to the value.
typedef struct TypeInfo {
    int64_t size;
    void (*retain)(void *value);
    void (*release)(void *value);
    // For a class whose `compare` looks at one or two `Int` fields first, in
    // this order: where they are in the object (0 for none), and whether
    // `compare` looks at nothing else (src/codegen/library.rs,
    // `leading_fields`). Maps read them instead of the key (`packed_key`).
    int64_t first;
    int64_t second;
    int64_t whole;
} TypeInfo;

// A function value: generated code calls `code` directly. The runtime calls
// it through an adapter generated per signature, which moves the arguments
// out of the given slots and stores the result.
typedef struct Closure {
    Object header;
    void *code;
} Closure;

typedef void (*Adapter0)(Closure *function, void *result);
typedef void (*Adapter1)(Closure *function, void *argument, void *result);
typedef void (*Adapter2)(Closure *function, void *first, void *second, void *result);
// The calls of a `map` or `filter` over a named function, compiled as one
// loop (codegen, `bulk_function`) so that the function is inlined into it:
// for each `index` from `from` to `to`, stores `index` at `next` (where a
// panic left off), calls the function with the argument at `arguments +
// index * argument_size` (retained first when `retain` is set: the
// argument stays where it is) and stores the result at `results + index *
// result_size`, as the adapter would.
typedef void (*Bulk)(Closure *function, char *arguments, int64_t argument_size, char *results,
                     int64_t result_size, int64_t from, int64_t to, volatile int64_t *next,
                     int64_t retain);

// ----- Lists -----------------------------------------------------------------

typedef struct List {
    Object header;
    int64_t length;
    const TypeInfo *element;
    _Alignas(8) char data[];  // at byte 32 on 32- and 64-bit targets alike
} List;

// A C array copied from a list of numbers (`List<Int32>` in a declaration):
// of C integers of type `kind`, of `float` (9) or `double` (10), or of the
// addresses of `Pointer` objects (11), in
// memory the caller frees after the call. A number the type cannot hold
// fails the call.
bool destrier_foreign_array(List *list, int64_t kind, void **out, String **failure) {
    int64_t length = list != NULL ? list->length : 0;
    static const size_t sizes[] = {1, 2, 4, 8, 1, 2, 4, 8, sizeof(size_t), sizeof(float), 8,
                                   sizeof(void *)};
    size_t size = sizes[kind];
    char *array = malloc(length > 0 ? (size_t)length * size : 1);
    if (array == NULL) {
        *failure = string_from_c("out of memory for the C array");
        return false;
    }
    for (int64_t index = 0; index < length; index++) {
        char *element = list->data + index * 8;
        char *slot = array + index * (int64_t)size;
        if (kind == 9 || kind == 10) {
            double value;
            memcpy(&value, element, 8);
            if (kind == 9) {
                float single = (float)value;
                memcpy(slot, &single, sizeof single);
            } else {
                memcpy(slot, &value, 8);
            }
            continue;
        }
        int64_t word;
        memcpy(&word, element, 8);
        if (kind == 11) {
            // The `address` of the `Pointer`, its only field.
            memcpy(&word, *(char **)element + sizeof(Object), 8);
        }
        uint64_t bits;
        if (!destrier_foreign_integer(word, kind == 11 ? 7 : kind, &bits, failure)) {
            free(array);
            return false;
        }
        // The low bytes, on the little-endian targets the runtime builds for.
        memcpy(slot, &bits, size);
    }
    *out = array;
    return true;
}

// Frees a C array made by `destrier_foreign_array` (its program may have
// a C function of its own named `free`).
void destrier_foreign_array_free(void *array) {
    free(array);
}


// Retains the value in `slot` (of the type `info` describes), without a
// call for the types the runtime knows.
static inline void slot_retain(const TypeInfo *info, void *slot) {
    if (info->retain == NULL) {
        return;
    }
    if (info->retain == destrier_retain_slot) {
        retain_object(*(Object **)slot);
    } else if (info->retain == destrier_retain_int_slot) {
        int64_t word = *(int64_t *)slot;
        if (!is_small(word) && word != 0) {
            retain_object((Object *)big_of(word));
        }
    } else {
        info->retain(slot);
    }
}

// Releases the value in `slot`, without a call for the types the runtime
// knows.
static inline void slot_release(const TypeInfo *info, void *slot) {
    if (info->release == destrier_release_slot) {
        release_object(*(Object **)slot);
    } else if (info->release == destrier_release_int_slot) {
        int64_t word = *(int64_t *)slot;
        if (!is_small(word) && word != 0) {
            release_object((Object *)big_of(word));
        }
    } else if (info->release != NULL) {
        info->release(slot);
    }
}

static void list_drop(Object *object) {
    List *list = (List *)object;
    if (list->element->release == NULL) {
        return;
    }
    if (list->element->release == destrier_release_int_slot) {
        const int64_t *words = (const int64_t *)list->data;
        for (int64_t index = 0; index < list->length; index++) {
            int64_t word = words[index];
            if (!is_small(word) && word != 0) {
                release_object((Object *)big_of(word));
            }
        }
        return;
    }
    if (list->element->release == destrier_release_slot) {
        Object **items = (Object **)list->data;
        for (int64_t index = 0; index < list->length; index++) {
            release_object(items[index]);
        }
        return;
    }
    for (int64_t index = 0; index < list->length; index++) {
        list->element->release(list->data + index * list->element->size);
    }
}

// A list with room for `length` elements, which the caller fills.
List *destrier_list_new(const TypeInfo *element, int64_t length) {
    List *list = destrier_allocate((int64_t)sizeof(List) + length * element->size, list_drop);
    list->length = length;
    list->element = element;
    return list;
}

static List *list_map_in_order(List *list, Closure *function, Adapter1 adapter,
                               const TypeInfo *result, Bulk bulk) {
    List *mapped = destrier_list_new(result, list->length);
    // Only count elements that exist, in case the function panics midway.
    mapped->length = 0;
    int64_t size = list->element->size;
    if (bulk != NULL) {
        bulk(function, list->data, size, mapped->data, result->size, 0, list->length,
             &mapped->length, 1);
        mapped->length = list->length;
        return mapped;
    }
    for (int64_t index = 0; index < list->length; index++) {
        char argument[size];
        memcpy(argument, list->data + index * size, (size_t)size);
        if (list->element->retain != NULL) {
            list->element->retain(argument);
        }
        adapter(function, argument, mapped->data + index * result->size);
        mapped->length = index + 1;
    }
    return mapped;
}

// The elements of `list` whose flag in `keep` is set, retained, in a new
// list.
static List *list_kept(List *list, const bool *keep) {
    const TypeInfo *element = list->element;
    List *kept = destrier_list_new(element, list->length);
    kept->length = 0;
    int64_t size = element->size;
    if (size == 8) {
        // One word each (Int, Float, any object): no copy of unknown size.
        const uint64_t *from = (const uint64_t *)list->data;
        uint64_t *to = (uint64_t *)kept->data;
        int64_t length = 0;
        uint64_t all = 1;
        for (int64_t index = 0; index < list->length; index++) {
            to[length] = from[index];
            all &= from[index];
            length += keep[index];
        }
        kept->length = length;
        // Small Ints (low bit set) hold nothing to retain.
        bool plain = element->retain == destrier_retain_int_slot && (all & 1);
        if (element->retain != NULL && !plain) {
            for (int64_t index = 0; index < length; index++) {
                slot_retain(element, &to[index]);
            }
        }
        return kept;
    }
    for (int64_t index = 0; index < list->length; index++) {
        if (!keep[index]) {
            continue;
        }
        char *slot = list->data + index * size;
        memcpy(kept->data + kept->length * size, slot, (size_t)size);
        slot_retain(element, slot);
        kept->length++;
    }
    return kept;
}

static List *list_filter_in_order(List *list, Closure *function, Adapter1 adapter) {
    const TypeInfo *element = list->element;
    int64_t size = element->size;
    List *kept = destrier_list_new(element, list->length);
    kept->length = 0;
    for (int64_t index = 0; index < list->length; index++) {
        char *slot = list->data + index * size;
        char argument[size];
        memcpy(argument, slot, (size_t)size);
        slot_retain(element, argument);
        bool keep = false;
        adapter(function, argument, &keep);
        if (keep) {
            memcpy(kept->data + kept->length * size, slot, (size_t)size);
            slot_retain(element, slot);
            kept->length++;
        }
    }
    return kept;
}

// `total` holds the owned starting value and receives the owned result.
void destrier_list_fold(List *list, void *total, Closure *function, Adapter2 adapter,
                       const TypeInfo *total_type) {
    int64_t size = list->element->size;
    for (int64_t index = 0; index < list->length; index++) {
        char item[size];
        memcpy(item, list->data + index * size, (size_t)size);
        if (list->element->retain != NULL) {
            list->element->retain(item);
        }
        char next[total_type->size];
        adapter(function, total, item, next);
        memcpy(total, next, (size_t)total_type->size);
    }
}
