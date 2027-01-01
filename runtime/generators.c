// Generators, and answers read as they arrive.
// Part of the runtime of every program: see runtime.c.

// ----- Generators ------------------------------------------------------------
//
// A generator describes a lazy sequence and can be consumed any number of
// times. Consuming it starts an iterator, which holds the position.

typedef struct Iterator {
    Object header;
    // Stores the next value (owned) in `out` and returns true, or returns
    // false at the end.
    bool (*next)(struct Iterator *iterator, void *out);
} Iterator;

typedef struct BlockProfile BlockProfile;

typedef struct Generator {
    Object header;
    Iterator *(*start)(struct Generator *generator);
    const TypeInfo *element;
    // Producing the values runs no effects, so they may be computed ahead,
    // in parallel batches.
    bool pure;
} Generator;

Iterator *destrier_generator_start(Generator *generator) {
    return generator->start(generator);
}

// Set while starting a generator for a loop that may stop early: mapped
// values are then computed one at a time, when the loop asks for them,
// never ahead (an item after the one where the loop stops could recurse
// forever).
static _Thread_local bool start_in_order;

Iterator *destrier_generator_start_in_order(Generator *generator) {
    bool saved = start_in_order;
    start_in_order = true;
    Iterator *iterator = generator->start(generator);
    start_in_order = saved;
    return iterator;
}

bool destrier_iterator_next(Iterator *iterator, void *out) {
    return iterator->next(iterator, out);
}

// Ranges: start..end, or start..=end when inclusive.

typedef struct Range {
    Generator generator;
    int64_t start;  // Int words
    int64_t end;
    bool inclusive;
} Range;

typedef struct RangeIterator {
    Iterator iterator;
    int64_t current;  // Int words, owned
    int64_t end;
    bool inclusive;
    bool done;
} RangeIterator;

static bool range_next(Iterator *iterator, void *out) {
    RangeIterator *range = (RangeIterator *)iterator;
    if (range->done) {
        return false;
    }
    int64_t order = destrier_int_compare(range->current, range->end);
    if (range->inclusive ? order > 0 : order >= 0) {
        range->done = true;
        return false;
    }
    int64_t current = range->current;
    // Small steps stay in generated-code territory: one add on the word.
    if (is_small(current) && current < small_word(SMALL_MAX)) {
        range->current = current + 2;
    } else {
        // The old word goes to the caller, who now owns it.
        range->current = destrier_int_add(current, small_word(1));
    }
    *(int64_t *)out = current;
    return true;
}

static void range_iterator_drop(Object *object) {
    RangeIterator *range = (RangeIterator *)object;
    destrier_int_release(range->current);
    destrier_int_release(range->end);
}

static Iterator *range_start(Generator *generator) {
    Range *range = (Range *)generator;
    RangeIterator *iterator = destrier_allocate(sizeof(RangeIterator), range_iterator_drop);
    iterator->iterator.next = range_next;
    iterator->current = range->start;
    iterator->end = range->end;
    destrier_int_retain(range->start);
    destrier_int_retain(range->end);
    iterator->inclusive = range->inclusive;
    iterator->done = false;
    return &iterator->iterator;
}

static const TypeInfo int_type = {sizeof(int64_t), destrier_retain_int_slot,
                                  destrier_release_int_slot};

static void range_drop(Object *object) {
    Range *range = (Range *)object;
    destrier_int_release(range->start);
    destrier_int_release(range->end);
}

// Borrows `start` and `end`.
Generator *destrier_range(int64_t start, int64_t end, int64_t inclusive) {
    destrier_int_retain(start);
    destrier_int_retain(end);
    Range *range = destrier_allocate(sizeof(Range), range_drop);
    range->generator.start = range_start;
    range->generator.element = &int_type;
    range->generator.pure = true;
    range->start = start;
    range->end = end;
    range->inclusive = inclusive != 0;
    return &range->generator;
}

// A list read as a generator, for `for` expressions over lists.

typedef struct ListGenerator {
    Generator generator;
    List *list;
} ListGenerator;

typedef struct ListIterator {
    Iterator iterator;
    List *list;
    int64_t index;
} ListIterator;

static void list_generator_drop(Object *object) {
    destrier_release(((ListGenerator *)object)->list);
}

static void list_iterator_drop(Object *object) {
    destrier_release(((ListIterator *)object)->list);
}

static bool list_next(Iterator *iterator, void *out) {
    ListIterator *items = (ListIterator *)iterator;
    if (items->index >= items->list->length) {
        return false;
    }
    const TypeInfo *element = items->list->element;
    char *slot = items->list->data + items->index * element->size;
    memcpy(out, slot, (size_t)element->size);
    if (element->retain != NULL) {
        element->retain(out);
    }
    items->index++;
    return true;
}

static Iterator *list_start(Generator *generator) {
    ListGenerator *source = (ListGenerator *)generator;
    ListIterator *iterator = destrier_allocate(sizeof(ListIterator), list_iterator_drop);
    iterator->iterator.next = list_next;
    destrier_retain(source->list);
    iterator->list = source->list;
    iterator->index = 0;
    return &iterator->iterator;
}

Generator *destrier_list_generator(List *list) {
    ListGenerator *generator = destrier_allocate(sizeof(ListGenerator), list_generator_drop);
    generator->generator.start = list_start;
    generator->generator.element = list->element;
    generator->generator.pure = true;
    destrier_retain(list);
    generator->list = list;
    return &generator->generator;
}

// `map` and `filter` on a generator, and `for` expressions, which map their
// body over the source.

typedef struct Mapped {
    Generator generator;
    Generator *source;
    Closure *function;
    void *adapter;
    // Set when the function is pure: how long calls take, for the pool.
    BlockProfile *profile;
    // Set for a named function: its calls as one loop (see `Bulk`).
    Bulk bulk;
} Mapped;

static Iterator *batch_start(Generator *generator, bool filter);

typedef struct MappedIterator {
    Iterator iterator;
    Iterator *source;
    const TypeInfo *source_element;
    Closure *function;
    void *adapter;
} MappedIterator;

static void mapped_drop(Object *object) {
    Mapped *mapped = (Mapped *)object;
    destrier_release(mapped->source);
    destrier_release(mapped->function);
}

static void mapped_iterator_drop(Object *object) {
    MappedIterator *mapped = (MappedIterator *)object;
    destrier_release(mapped->source);
    destrier_release(mapped->function);
}

static bool map_next(Iterator *iterator, void *out) {
    MappedIterator *mapped = (MappedIterator *)iterator;
    char item[mapped->source_element->size];
    if (!mapped->source->next(mapped->source, item)) {
        return false;
    }
    ((Adapter1)mapped->adapter)(mapped->function, item, out);
    return true;
}

static bool filter_next(Iterator *iterator, void *out) {
    MappedIterator *mapped = (MappedIterator *)iterator;
    const TypeInfo *element = mapped->source_element;
    for (;;) {
        char item[element->size];
        if (!mapped->source->next(mapped->source, item)) {
            return false;
        }
        char argument[element->size];
        memcpy(argument, item, (size_t)element->size);
        if (element->retain != NULL) {
            element->retain(argument);
        }
        bool keep = false;
        ((Adapter1)mapped->adapter)(mapped->function, argument, &keep);
        if (keep) {
            memcpy(out, item, (size_t)element->size);
            return true;
        }
        if (element->release != NULL) {
            element->release(item);
        }
    }
}

static Iterator *mapped_start_with(Generator *generator, bool (*next)(Iterator *, void *)) {
    Mapped *mapped = (Mapped *)generator;
    MappedIterator *iterator = destrier_allocate(sizeof(MappedIterator), mapped_iterator_drop);
    iterator->iterator.next = next;
    iterator->source = mapped->source->start(mapped->source);
    iterator->source_element = mapped->source->element;
    destrier_retain(mapped->function);
    iterator->function = mapped->function;
    iterator->adapter = mapped->adapter;
    return &iterator->iterator;
}

static Iterator *map_start(Generator *generator) {
    if (generator->pure && !start_in_order) {
        return batch_start(generator, false);
    }
    return mapped_start_with(generator, map_next);
}

static Iterator *filter_start(Generator *generator) {
    if (generator->pure && !start_in_order) {
        return batch_start(generator, true);
    }
    return mapped_start_with(generator, filter_next);
}

static Generator *mapped_new(Generator *source, Closure *function, void *adapter,
                             const TypeInfo *element, Iterator *(*start)(Generator *),
                             BlockProfile *profile) {
    Mapped *mapped = destrier_allocate(sizeof(Mapped), mapped_drop);
    mapped->generator.start = start;
    mapped->generator.element = element;
    mapped->generator.pure = profile != NULL && source->pure;
    mapped->profile = profile;
    destrier_retain(source);
    mapped->source = source;
    destrier_retain(function);
    mapped->function = function;
    mapped->adapter = adapter;
    mapped->bulk = NULL;
    return &mapped->generator;
}

// `profile` is NULL unless the compiler knows the function is pure.
Generator *destrier_generator_map(Generator *source, Closure *function, Adapter1 adapter,
                                 const TypeInfo *result, BlockProfile *profile) {
    return mapped_new(source, function, (void *)adapter, result, map_start, profile);
}

// `map` over a named function, whose calls the compiler gave as one loop.
Generator *destrier_generator_map_bulk(Generator *source, Closure *function, Adapter1 adapter,
                                      const TypeInfo *result, BlockProfile *profile, Bulk bulk) {
    Generator *generator =
        mapped_new(source, function, (void *)adapter, result, map_start, profile);
    ((Mapped *)generator)->bulk = bulk;
    return generator;
}

Generator *destrier_generator_filter(Generator *source, Closure *function, Adapter1 adapter,
                                    BlockProfile *profile) {
    return mapped_new(source, function, (void *)adapter, source->element, filter_start, profile);
}

static List *mapped_range_to_list(Mapped *mapped, int64_t first, int64_t count);

// The first value and the number of values of a range of small Ints.
static bool range_count(Generator *generator, int64_t *first, int64_t *count) {
    if (generator->start != range_start) {
        return false;
    }
    Range *range = (Range *)generator;
    if (!is_small(range->start) || !is_small(range->end)) {
        return false;
    }
    int64_t start = small_value(range->start);
    int64_t end = small_value(range->end) + (range->inclusive ? 1 : 0);
    *first = start;
    *count = end > start ? end - start : 0;
    return true;
}

List *destrier_generator_to_list(Generator *generator) {
    const TypeInfo *element = generator->element;
    // A pure function over a range, `(0..n).map(f)` or `for i in 0..n {...}`:
    // the length is known, so the calls write their results into the list
    // itself, in batches, instead of one by one through an iterator into a
    // list that grows.
    int64_t first, count;
    if (generator->start == map_start && generator->pure && !start_in_order &&
        ((Mapped *)generator)->profile != NULL &&
        range_count(((Mapped *)generator)->source, &first, &count) && count > 0 &&
        count <= ((int64_t)1 << 40) / element->size) {
        return mapped_range_to_list((Mapped *)generator, first, count);
    }
    int64_t capacity = 8;
    List *list = destrier_list_new(element, capacity);
    list->length = 0;
    Iterator *iterator = generator->start(generator);
    for (;;) {
        if (list->length == capacity) {
            capacity *= 2;
            list = object_resize(list, sizeof(List) + (size_t)(capacity * element->size));
        }
        if (!iterator->next(iterator, list->data + list->length * element->size)) {
            break;
        }
        list->length++;
    }
    destrier_release(iterator);
    return list;
}

// `destrier_map_from_list`, with the items of a generator, one at a time.
Map *destrier_map_from_generator(Map *map, Generator *generator, PairSplitter split) {
    const TypeInfo *element = generator->element;
    Iterator *iterator = generator->start(generator);
    char item[element->size > 0 ? element->size : 1];
    while (iterator->next(iterator, item)) {
        if (split != NULL) {
            char key[map->key_type->size];
            char value[map->value_type != NULL && map->value_type->size > 0 ? map->value_type->size : 1];
            split(item, key, value);
            map = destrier_map_with_owned(map, key, value);
            if (element->release != NULL) {
                element->release(item);
            }
        } else {
            map = destrier_map_with_owned(map, item, NULL);
        }
    }
    destrier_release(iterator);
    return map;
}

void destrier_generator_fold(Generator *generator, void *total, Closure *function, Adapter2 adapter,
                            const TypeInfo *total_type) {
    Iterator *iterator = generator->start(generator);
    for (;;) {
        char item[generator->element->size];
        if (!iterator->next(iterator, item)) {
            break;
        }
        char next[total_type->size];
        adapter(function, total, item, next);
        memcpy(total, next, (size_t)total_type->size);
    }
    destrier_release(iterator);
}

// `any`, `all`, `find` and `count` of a generator. Mode 0 (`find`) moves the
// first item that passes to `found` and gives 1, or 0 without one; 1 (`any`)
// and 2 (`all`) give the answer; 3 counts. The first three take the items one
// at a time, so that none after the answer is computed.
int64_t destrier_generator_search(Generator *generator, Closure *function, Adapter1 adapter,
                                  int64_t mode, void *found) {
    const TypeInfo *element = generator->element;
    Iterator *iterator =
        mode == 3 ? generator->start(generator) : destrier_generator_start_in_order(generator);
    int64_t result = mode == 2;
    char item[element->size], argument[element->size];
    while (iterator->next(iterator, item)) {
        memcpy(argument, item, (size_t)element->size);
        if (mode == 0) {
            retain_element(element, argument);
        }
        bool passed = false;
        adapter(function, argument, &passed);
        if (mode == 3) {
            result += passed;
        } else if (mode == 0) {
            if (passed) {
                memcpy(found, item, (size_t)element->size);
                result = 1;
                break;
            }
            if (element->release != NULL) {
                element->release(item);
            }
        } else if (passed == (mode == 1)) {
            result = mode == 1;
            break;
        }
    }
    destrier_release(iterator);
    return result;
}

// One side of `zip`: a list, or a generator being read.
typedef struct {
    List *list;
    Iterator *iterator;
    const TypeInfo *element;
} ZipSide;

static ZipSide zip_side(void *source, int64_t lazy) {
    if (lazy) {
        Generator *generator = source;
        return (ZipSide){NULL, destrier_generator_start_in_order(generator), generator->element};
    }
    List *list = source;
    return (ZipSide){list, NULL, list->element};
}

// Stores the item at `index` (owned) in `out`, or gives false at the end.
static bool zip_next(ZipSide *side, int64_t index, void *out) {
    if (side->iterator != NULL) {
        return side->iterator->next(side->iterator, out);
    }
    if (index >= side->list->length) {
        return false;
    }
    memcpy(out, element_at(side->list, index), (size_t)side->element->size);
    retain_element(side->element, out);
    return true;
}

// `first.zip(second)`: a pair of the items at each position, as many as the
// shorter one has. Generators are read one item at a time, in order, so that
// one without an end can be beside a list.
List *destrier_zip(void *first, int64_t first_lazy, void *second, int64_t second_lazy,
                   const TypeInfo *pair_type, PairBuilder build) {
    ZipSide left = zip_side(first, first_lazy);
    ZipSide right = zip_side(second, second_lazy);
    // A list says how many there can be, and is asked first.
    int64_t most = INT64_MAX;
    if (!first_lazy) {
        most = left.list->length;
    }
    if (!second_lazy && right.list->length < most) {
        most = right.list->length;
    }
    int64_t room = most == INT64_MAX ? 16 : most;
    char *pairs = allocate_bytes((size_t)((room > 0 ? room : 1) * pair_type->size));
    char one[left.element->size > 0 ? left.element->size : 1];
    char other[right.element->size > 0 ? right.element->size : 1];
    int64_t count = 0;
    while (count < most && zip_next(&left, count, one)) {
        if (!zip_next(&right, count, other)) {
            if (left.element->release != NULL) {
                left.element->release(one);
            }
            break;
        }
        if (count == room) {
            room *= 2;
            char *larger = allocate_bytes((size_t)(room * pair_type->size));
            memcpy(larger, pairs, (size_t)(count * pair_type->size));
            free(pairs);
            pairs = larger;
        }
        build(one, other, pairs + count * pair_type->size);
        count++;
    }
    if (left.iterator != NULL) {
        destrier_release(left.iterator);
    }
    if (right.iterator != NULL) {
        destrier_release(right.iterator);
    }
    List *zipped = destrier_list_new(pair_type, count);
    memcpy(zipped->data, pairs, (size_t)(count * pair_type->size));
    free(pairs);
    return zipped;
}

// ----- Library: streamed HTTP answers ----------------------------------------

// `http.stream`: the request runs on a thread of its own, which hands the
// body over as it comes. The generator it gives holds the transfer: its
// items are the body's pieces, each one byte telling what it is ('d' for
// bytes of the body, 'e' for why the transfer broke) and then the bytes.
// Dropping the generator, read or not, stops the transfer.

// A piece: its tag, then its bytes.
static String *http_piece(char tag, const char *bytes, size_t length) {
    char *joined = allocate_bytes(length + 1);
    joined[0] = tag;
    if (length > 0) {
        memcpy(joined + 1, bytes, length);
    }
    String *piece = destrier_string_new(joined, (int64_t)(length + 1));
    free(joined);
    return piece;
}

#ifndef DESTRIER_WEB

enum {
    CURL_NOPROGRESS = 43,
    CURL_LOW_SPEED_LIMIT = 19,
    CURL_LOW_SPEED_TIME = 20,
    CURL_CONNECTTIMEOUT_MS = 156,
    CURL_XFERINFOFUNCTION = 20219,
    CURL_XFERINFODATA = 10057,
};

// How much of the body may wait for the program before the transfer waits.
#define HTTP_STREAM_AHEAD (1 << 20)

typedef struct HttpShared {
    pthread_mutex_t lock;
    pthread_cond_t changed;
    // The thread and the generator: the last one to let go frees it.
    int users;
    Buffer head;
    bool head_done;
    long status;
    Buffer data;
    bool finished;
    bool cancelled;
    bool failure_told;
    int code;
    char problem[256];
    // The request, as plain copies: the thread makes its own strings.
    char *method, *url, *headers, *body;
    int64_t body_length;
    int64_t milliseconds;
} HttpShared;

typedef struct HttpStream {
    Generator generator;
    HttpShared *shared;
    bool started;
} HttpStream;

typedef struct HttpStreamIterator {
    Iterator iterator;
    HttpStream *stream;
} HttpStreamIterator;

static void http_shared_leave(HttpShared *shared) {
    pthread_mutex_lock(&shared->lock);
    int left = --shared->users;
    pthread_mutex_unlock(&shared->lock);
    if (left > 0) {
        return;
    }
    free(shared->head.bytes);
    free(shared->data.bytes);
    free(shared->method);
    free(shared->url);
    free(shared->headers);
    free(shared->body);
    pthread_mutex_destroy(&shared->lock);
    pthread_cond_destroy(&shared->changed);
    free(shared);
}

// A header line of the answer. The empty line after the last header of the
// final answer (not one followed to another URL, nor 100 Continue) makes
// the head known.
static size_t http_stream_header(char *bytes, size_t size, size_t count, void *data) {
    HttpShared *shared = data;
    size_t length = size * count;
    size_t kept = length;
    while (kept > 0 && (bytes[kept - 1] == '\n' || bytes[kept - 1] == '\r')) {
        kept--;
    }
    pthread_mutex_lock(&shared->lock);
    if (length >= 5 && memcmp(bytes, "HTTP/", 5) == 0) {
        shared->head.length = 0;
        long status = 0;
        const char *space = memchr(bytes, ' ', length);
        if (space != NULL) {
            status = strtol(space + 1, NULL, 10);
        }
        shared->status = status;
    }
    if (kept > 0) {
        buffer_add(&shared->head, bytes, kept);
        buffer_add(&shared->head, "\n", 1);
    } else if (shared->status >= 200) {
        bool moved = false;
        if (shared->status >= 300 && shared->status < 400 && shared->head.bytes != NULL) {
            for (const char *at = shared->head.bytes; *at != '\0';) {
                if (strncasecmp(at, "location:", 9) == 0) {
                    moved = true;
                }
                const char *next = strchr(at, '\n');
                if (next == NULL) {
                    break;
                }
                at = next + 1;
            }
        }
        if (!moved) {
            shared->head_done = true;
            pthread_cond_broadcast(&shared->changed);
        }
    }
    pthread_mutex_unlock(&shared->lock);
    return length;
}

static size_t http_stream_body(char *bytes, size_t size, size_t count, void *data) {
    HttpShared *shared = data;
    size_t length = size * count;
    pthread_mutex_lock(&shared->lock);
    shared->head_done = true;
    while (!shared->cancelled && shared->data.length > HTTP_STREAM_AHEAD) {
        pthread_cond_wait(&shared->changed, &shared->lock);
    }
    if (shared->cancelled) {
        pthread_mutex_unlock(&shared->lock);
        return 0;
    }
    buffer_add(&shared->data, bytes, length);
    pthread_cond_broadcast(&shared->changed);
    pthread_mutex_unlock(&shared->lock);
    return length;
}

// Called by curl about once a second, also while nothing comes: stops a
// transfer whose generator is gone.
static int http_stream_progress(void *data, long long a, long long b, long long c,
                                long long d) {
    (void)a, (void)b, (void)c, (void)d;
    HttpShared *shared = data;
    pthread_mutex_lock(&shared->lock);
    bool cancelled = shared->cancelled;
    pthread_mutex_unlock(&shared->lock);
    return cancelled ? 1 : 0;
}

static void *http_stream_thread(void *argument) {
    HttpShared *shared = argument;
    Curl *handle = curl.easy_init();
    int code = -1;
    char problem[256] = "";
    if (handle == NULL) {
        snprintf(problem, sizeof problem, "cannot start an HTTP request");
    } else {
        String *method = string_from_c(shared->method);
        String *url = string_from_c(shared->url);
        String *headers = string_from_c(shared->headers);
        String *body = destrier_string_new(shared->body, shared->body_length);
        CurlList *list = http_setup(&curl, handle, method, url, headers, body, problem);
        // The strings go at once (a leak check at the end of the program
        // must not find them while a stopped transfer winds down): curl
        // copied all but the body, which it reads from the plain copy.
        if (strcmp(shared->method, "GET") != 0 && strcmp(shared->method, "HEAD") != 0) {
            curl.easy_setopt(handle, CURL_POSTFIELDS, shared->body);
        }
        destrier_release(method);
        destrier_release(url);
        destrier_release(headers);
        destrier_release(body);
        curl.easy_setopt(handle, CURL_WRITEFUNCTION, http_stream_body);
        curl.easy_setopt(handle, CURL_WRITEDATA, shared);
        curl.easy_setopt(handle, CURL_HEADERFUNCTION, http_stream_header);
        curl.easy_setopt(handle, CURL_HEADERDATA, shared);
        curl.easy_setopt(handle, CURL_NOPROGRESS, 0L);
        curl.easy_setopt(handle, CURL_XFERINFOFUNCTION, http_stream_progress);
        curl.easy_setopt(handle, CURL_XFERINFODATA, shared);
        if (shared->milliseconds > 0) {
            // The timeout is the longest wait for the connection, and then
            // for each next piece of the body.
            long seconds = (long)((shared->milliseconds + 999) / 1000);
            curl.easy_setopt(handle, CURL_CONNECTTIMEOUT_MS, (long)shared->milliseconds);
            curl.easy_setopt(handle, CURL_LOW_SPEED_LIMIT, 1L);
            curl.easy_setopt(handle, CURL_LOW_SPEED_TIME, seconds);
#ifdef DESTRIER_HTTP_NATIVE
            curl.easy_setopt(handle, CURL_TIMEOUT_MS, (long)shared->milliseconds);
#endif
        }
        code = curl.easy_perform(handle);
        long status = 0;
        curl.easy_getinfo(handle, CURL_RESPONSE_CODE, &status);
        curl.slist_free_all(list);
        pthread_mutex_lock(&shared->lock);
        if (status > 0) {
            shared->status = status;
        }
        pthread_mutex_unlock(&shared->lock);
        if (code != 0) {
            http_rule_told(problem);
        }
        if (code != 0 && problem[0] == '\0') {
            snprintf(problem, sizeof problem, "%s", curl.easy_strerror(code));
        }
        curl.easy_cleanup(handle);
    }
    pthread_mutex_lock(&shared->lock);
    shared->code = code;
    memcpy(shared->problem, problem, sizeof problem);
    shared->finished = true;
    shared->head_done = true;
    pthread_cond_broadcast(&shared->changed);
    pthread_mutex_unlock(&shared->lock);
    http_shared_leave(shared);
    return NULL;
}

static void http_stream_drop(Object *object) {
    HttpShared *shared = ((HttpStream *)object)->shared;
    pthread_mutex_lock(&shared->lock);
    shared->cancelled = true;
    pthread_cond_broadcast(&shared->changed);
    pthread_mutex_unlock(&shared->lock);
    http_shared_leave(shared);
}

static void http_stream_iterator_drop(Object *object) {
    destrier_release(((HttpStreamIterator *)object)->stream);
}

static bool http_stream_next(Iterator *iterator, void *out) {
    HttpShared *shared = ((HttpStreamIterator *)iterator)->stream->shared;
    // What the program printed shows before it waits, which can be long.
    fflush(stdout);
    pthread_mutex_lock(&shared->lock);
    while (shared->data.length == 0 && !shared->finished) {
        pthread_cond_wait(&shared->changed, &shared->lock);
    }
    String *piece = NULL;
    if (shared->data.length > 0) {
        piece = http_piece('d', shared->data.bytes, shared->data.length);
        shared->data.length = 0;
        pthread_cond_broadcast(&shared->changed);
    } else if (shared->code != 0 && !shared->failure_told) {
        shared->failure_told = true;
        piece = http_piece('e', shared->problem, strlen(shared->problem));
    }
    pthread_mutex_unlock(&shared->lock);
    if (piece == NULL) {
        return false;
    }
    memcpy(out, &piece, sizeof piece);
    return true;
}

static Iterator *http_stream_start(Generator *generator) {
    HttpStream *stream = (HttpStream *)generator;
    HttpStreamIterator *iterator =
        destrier_allocate(sizeof(HttpStreamIterator), http_stream_iterator_drop);
    iterator->iterator.next = http_stream_next;
    destrier_retain(stream);
    iterator->stream = stream;
    // A generator is read once: a second loop over it gets nothing more
    // than what the first one left.
    stream->started = true;
    return &iterator->iterator;
}

// Starts a request whose body is read as it comes.
Generator *destrier_http_stream(String *method, String *url, String *headers, String *body,
                                int64_t timeout_word, const TypeInfo *info) {
    pthread_once(&curl_once, load_curl);
    HttpShared *shared = calloc(1, sizeof *shared);
    if (shared == NULL) {
        out_of_memory();
    }
    pthread_mutex_init(&shared->lock, NULL);
    pthread_cond_init(&shared->changed, NULL);
    shared->users = 1;
    shared->method = copy_text(method->bytes);
    shared->url = copy_text(url->bytes);
    shared->headers = copy_text(headers->bytes);
    shared->body = allocate_bytes((size_t)body->length + 1);
    memcpy(shared->body, body->bytes, (size_t)body->length);
    shared->body_length = body->length;
    shared->milliseconds = is_small(timeout_word) ? timeout_word >> 1 : 0;
    HttpStream *stream = destrier_allocate(sizeof(HttpStream), http_stream_drop);
    stream->generator.start = http_stream_start;
    stream->generator.element = info;
    stream->generator.pure = false;
    stream->shared = shared;
    pthread_t thread;
    const char *refusal =
        curl.problem != NULL ? curl.problem : http_refusal(method, url, headers);
    if (refusal != NULL) {
        snprintf(shared->problem, sizeof shared->problem, "%s", refusal);
        shared->code = -1;
        shared->finished = shared->head_done = true;
    } else {
        shared->users = 2;
        if (pthread_create(&thread, NULL, http_stream_thread, shared) != 0) {
            shared->users = 1;
            snprintf(shared->problem, sizeof shared->problem, "cannot start a thread");
            shared->code = -1;
            shared->finished = shared->head_done = true;
        } else {
            pthread_detach(thread);
        }
    }
    return &stream->generator;
}

// Waits for the head of a streamed answer: as `destrier_http` gives it,
// with an empty body; or NULL, with why in `error`, when no answer came.
String *destrier_http_head(Generator *generator, String **error) {
    HttpShared *shared = ((HttpStream *)generator)->shared;
    fflush(stdout);
    pthread_mutex_lock(&shared->lock);
    while (!shared->head_done) {
        pthread_cond_wait(&shared->changed, &shared->lock);
    }
    String *answer = NULL;
    if (shared->finished && shared->code != 0 && shared->status == 0) {
        shared->failure_told = true;
        *error = string_from_c(shared->problem);
    } else {
        Buffer result = {0};
        char number[32];
        int written = snprintf(number, sizeof number, "%ld\n", shared->status);
        buffer_add(&result, number, (size_t)written);
        buffer_add(&result, shared->head.bytes == NULL ? "" : shared->head.bytes,
                   shared->head.length);
        buffer_add(&result, "\n", 1);
        answer = destrier_string_new(result.bytes, (int64_t)result.length);
        free(result.bytes);
    }
    pthread_mutex_unlock(&shared->lock);
    return answer;
}

// Writes the body of an answer into a file as it comes, and gives the rest
// as `destrier_http` does, with an empty body.
static size_t http_file_body(char *bytes, size_t size, size_t count, void *data) {
    return fwrite(bytes, size, count, data) * size;
}

String *destrier_http_download(String *method, String *url, String *headers, String *body,
                               int64_t timeout_word, String *path, String **error) {
    pthread_once(&curl_once, load_curl);
    if (curl.problem != NULL) {
        *error = string_from_c(curl.problem);
        return NULL;
    }
    const char *refusal = http_refusal(method, url, headers);
    if (refusal != NULL) {
        *error = string_from_c(refusal);
        return NULL;
    }
    FILE *file = fopen(path->bytes, "wb");
    if (file == NULL) {
        char message[600];
        snprintf(message, sizeof message, "cannot write %.256s: %s", path->bytes,
                 strerror(errno));
        *error = string_from_c(message);
        return NULL;
    }
    Curl *handle = curl.easy_init();
    if (handle == NULL) {
        fclose(file);
        *error = string_from_c("cannot start an HTTP request");
        return NULL;
    }
    char problem[256] = "";
    Buffer head = {0};
    CurlList *list = http_setup(&curl, handle, method, url, headers, body, problem);
    int64_t milliseconds = is_small(timeout_word) ? timeout_word >> 1 : 0;
    curl.easy_setopt(handle, CURL_WRITEFUNCTION, http_file_body);
    curl.easy_setopt(handle, CURL_WRITEDATA, file);
    curl.easy_setopt(handle, CURL_HEADERFUNCTION, http_header);
    curl.easy_setopt(handle, CURL_HEADERDATA, &head);
    if (milliseconds > 0) {
        long seconds = (long)((milliseconds + 999) / 1000);
        curl.easy_setopt(handle, CURL_CONNECTTIMEOUT_MS, (long)milliseconds);
        curl.easy_setopt(handle, CURL_LOW_SPEED_LIMIT, 1L);
        curl.easy_setopt(handle, CURL_LOW_SPEED_TIME, seconds);
#ifdef DESTRIER_HTTP_NATIVE
        curl.easy_setopt(handle, CURL_TIMEOUT_MS, (long)milliseconds);
#endif
    }
    int code = curl.easy_perform(handle);
    long status = 0;
    curl.easy_getinfo(handle, CURL_RESPONSE_CODE, &status);
    curl.slist_free_all(list);
    curl.easy_cleanup(handle);
    bool written = fclose(file) == 0;
    if (code != 0 || !written) {
        *error = string_from_c(code != 0 ? (problem[0] != '\0' ? problem : curl.easy_strerror(code))
                                         : strerror(errno));
        free(head.bytes);
        return NULL;
    }
    Buffer result = {0};
    char number[32];
    int length = snprintf(number, sizeof number, "%ld\n", status);
    buffer_add(&result, number, (size_t)length);
    buffer_add(&result, head.bytes == NULL ? "" : head.bytes, head.length);
    buffer_add(&result, "\n", 1);
    String *text = destrier_string_new(result.bytes, (int64_t)result.length);
    free(result.bytes);
    free(head.bytes);
    return text;
}

#else

// A page makes its requests with `fetch`: no streams there.
typedef struct HttpStream {
    Generator generator;
} HttpStream;

static bool http_stream_next(Iterator *iterator, void *out) {
    (void)iterator, (void)out;
    return false;
}

static Iterator *http_stream_start(Generator *generator) {
    (void)generator;
    Iterator *iterator = destrier_allocate(sizeof(Iterator), NULL);
    iterator->next = http_stream_next;
    return iterator;
}

Generator *destrier_http_stream(String *method, String *url, String *headers, String *body,
                                int64_t timeout_word, const TypeInfo *info) {
    (void)method, (void)url, (void)headers, (void)body, (void)timeout_word;
    HttpStream *stream = destrier_allocate(sizeof(HttpStream), NULL);
    stream->generator.start = http_stream_start;
    stream->generator.element = info;
    stream->generator.pure = false;
    return &stream->generator;
}

String *destrier_http_head(Generator *generator, String **error) {
    (void)generator;
    *error = string_from_c("a page cannot stream HTTP answers");
    return NULL;
}

String *destrier_http_download(String *method, String *url, String *headers, String *body,
                               int64_t timeout_word, String *path, String **error) {
    (void)method, (void)url, (void)headers, (void)body, (void)timeout_word, (void)path;
    *error = string_from_c("a page cannot download into files");
    return NULL;
}

#endif

// The lines of tagged pieces (see above), each tagged the same way: a
// line ends at "\n" (a "\r" before it goes too); the last one may end
// without. A piece telling a failure comes after the lines before it.
typedef struct PieceLines {
    Generator generator;
    Generator *source;
} PieceLines;

typedef struct PieceLinesIterator {
    Iterator iterator;
    Iterator *source;
    Buffer partial;
    size_t taken;     // bytes of `partial` already given as lines
    size_t searched;  // bytes after those known to hold no line break
    String *failure;
    bool ended;
} PieceLinesIterator;

static void piece_lines_drop(Object *object) {
    destrier_release(((PieceLines *)object)->source);
}

static void piece_lines_iterator_drop(Object *object) {
    PieceLinesIterator *lines = (PieceLinesIterator *)object;
    destrier_release(lines->source);
    destrier_release(lines->failure);
    free(lines->partial.bytes);
}

static bool piece_lines_next(Iterator *iterator, void *out) {
    PieceLinesIterator *lines = (PieceLinesIterator *)iterator;
    for (;;) {
        char *bytes = lines->partial.bytes == NULL ? NULL : lines->partial.bytes + lines->taken;
        size_t length = lines->partial.length - lines->taken;
        char *end = length == lines->searched
                        ? NULL
                        : memchr(bytes + lines->searched, '\n', length - lines->searched);
        lines->searched = end != NULL ? 0 : length;
        if (end != NULL || (lines->ended && length > 0)) {
            size_t taken = end != NULL ? (size_t)(end - bytes) + 1 : length;
            size_t kept = end != NULL ? (size_t)(end - bytes) : taken;
            if (kept > 0 && bytes[kept - 1] == '\r') {
                kept--;
            }
            String *line = http_piece('d', bytes, kept);
            lines->taken += taken;
            lines->searched = 0;
            memcpy(out, &line, sizeof line);
            return true;
        }
        if (lines->ended) {
            if (lines->failure != NULL) {
                String *failure = lines->failure;
                lines->failure = NULL;
                memcpy(out, &failure, sizeof failure);
                return true;
            }
            return false;
        }
        if (lines->taken > 0) {
            memmove(lines->partial.bytes, bytes, length);
            lines->partial.length = length;
            lines->taken = 0;
        }
        String *piece = NULL;
        if (!destrier_iterator_next(lines->source, &piece)) {
            lines->ended = true;
            continue;
        }
        if (piece->length > 0 && piece->bytes[0] == 'd') {
            buffer_add(&lines->partial, piece->bytes + 1, (size_t)piece->length - 1);
            destrier_release(piece);
        } else {
            destrier_release(lines->failure);
            lines->failure = piece;
            lines->ended = true;
        }
    }
}

static Iterator *piece_lines_start(Generator *generator) {
    PieceLines *lines = (PieceLines *)generator;
    PieceLinesIterator *iterator =
        destrier_allocate(sizeof(PieceLinesIterator), piece_lines_iterator_drop);
    memset((char *)iterator + sizeof(Object), 0, sizeof *iterator - sizeof(Object));
    iterator->iterator.next = piece_lines_next;
    iterator->source = destrier_generator_start(lines->source);
    return &iterator->iterator;
}

Generator *destrier_piece_lines(Generator *source, const TypeInfo *info) {
    PieceLines *lines = destrier_allocate(sizeof(PieceLines), piece_lines_drop);
    lines->generator.start = piece_lines_start;
    lines->generator.element = info;
    lines->generator.pure = false;
    destrier_retain(source);
    lines->source = source;
    return &lines->generator;
}
