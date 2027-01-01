// Texts put together as one, for an operation of the runtime: each its
// length in bytes, `:`, then the text. The library writes them with
// `pack_fields([...])` and reads them with `unpack_fields(text)`.

// Reads the field at `*at` (before `end`): sets its bytes and length and
// moves past it. False when the text is not a field.
static bool field_next(const char **at, const char *end, const char **bytes, size_t *length) {
    const char *cursor = *at;
    size_t size = 0;
    if (cursor >= end || *cursor < '0' || *cursor > '9') {
        return false;
    }
    while (cursor < end && *cursor >= '0' && *cursor <= '9') {
        size = size * 10 + (size_t)(*cursor - '0');
        cursor++;
        if (size > (size_t)(end - cursor)) {
            return false;
        }
    }
    if (cursor >= end || *cursor != ':' || (size_t)(end - cursor - 1) < size) {
        return false;
    }
    *bytes = cursor + 1;
    *length = size;
    *at = cursor + 1 + size;
    return true;
}

// The fields of a text, as copies ended by a zero byte.
typedef struct Fields {
    char **items;
    size_t *lengths;
    size_t count;
} Fields;

static Fields fields_of(const char *bytes, size_t length) {
    Fields fields = {0};
    size_t room = 0;
    const char *at = bytes;
    const char *item;
    size_t size;
    while (field_next(&at, bytes + length, &item, &size)) {
        if (fields.count == room) {
            room = room == 0 ? 8 : room * 2;
            fields.items = realloc(fields.items, room * sizeof(char *));
            fields.lengths = realloc(fields.lengths, room * sizeof(size_t));
            if (fields.items == NULL || fields.lengths == NULL) {
                out_of_memory();
            }
        }
        char *copy = allocate_bytes(size + 1);
        memcpy(copy, item, size);
        copy[size] = '\0';
        fields.items[fields.count] = copy;
        fields.lengths[fields.count] = size;
        fields.count++;
    }
    return fields;
}

// The first fields of a text, at most `room`, as copies put into `fields`;
// gives how many.
static size_t fields_into(const char *bytes, size_t length, char **fields, size_t room) {
    size_t count = 0;
    const char *at = bytes;
    const char *item;
    size_t size;
    while (count < room && field_next(&at, bytes + length, &item, &size)) {
        fields[count++] = strndup(item, size);
    }
    return count;
}

static void fields_free(Fields *fields) {
    for (size_t index = 0; index < fields->count; index++) {
        free(fields->items[index]);
    }
    free(fields->items);
    free(fields->lengths);
    *fields = (Fields){0};
}

static const char *field_at(const Fields *fields, size_t index) {
    return index < fields->count ? fields->items[index] : "";
}

// Writes what starts a field of `length` bytes into `out`, which has room
// for 32; gives how many bytes that took.
static size_t field_start(char *out, size_t length) {
    return (size_t)snprintf(out, 32, "%zu:", length);
}

// `pack_fields(fields)`: the texts as one.
String *destrier_pack_fields(List *list) {
    String **items = (String **)list->data;
    char start[32];
    int64_t length = 0;
    for (int64_t index = 0; index < list->length; index++) {
        length += (int64_t)field_start(start, (size_t)items[index]->length) + items[index]->length;
    }
    String *packed = destrier_allocate((int64_t)sizeof(String) + length + 1, NULL);
    packed->length = length;
    char *at = packed->bytes;
    for (int64_t index = 0; index < list->length; index++) {
        size_t size = (size_t)items[index]->length;
        size_t started = field_start(start, size);
        memcpy(at, start, started);
        memcpy(at + started, items[index]->bytes, size);
        at += started + size;
    }
    *at = '\0';
    return packed;
}

// `unpack_fields(text)`: the fields of a text made of fields. Stops at the
// first part that is not one.
List *destrier_unpack_fields(String *text, const TypeInfo *info) {
    Pieces pieces = {0};
    const char *at = text->bytes;
    const char *end = text->bytes + text->length;
    const char *item;
    size_t length;
    while (field_next(&at, end, &item, &length)) {
        pieces_add(&pieces, info, item, (int64_t)length);
    }
    return pieces_finish(&pieces, info);
}
