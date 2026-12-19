// ----- Vector indexes kept by the program ------------------------------------------------
//
// Included in sql.c. `embedding: Vector(64) (index)` asks for an approximate
// index for `order_by(T.embedding.distance(v)).limit(n)`. Postgres and
// MariaDB keep one themselves (HNSW, VECTOR INDEX). SQLite, MongoDB and
// Redis have none the runtime can count on, so the program keeps one: an
// HNSW graph (Malkov and Yashunin, "Efficient and robust approximate nearest
// neighbor search using Hierarchical Navigable Small World graphs") of each
// indexed column, in memory, built in the background when the program opens
// the database and kept up to date from the changes the database records (see each driver below).
//
// The graph only proposes rows: a search asks it for the `ef` nearest
// (`VECTOR_EF`, more when the query wants more), then the database runs the
// statement on those rows only, measuring each exactly. A row changed since
// the graph last read it is therefore never given with a stale distance, and
// a row deleted is never given at all. When the statement's conditions leave
// fewer rows than its limit, the search is tried again with a larger `ef`,
// then without the index: a filtered search never gives fewer rows than an
// exact one would.
//
// As with pgvector's HNSW, a row whose distance is none (a missing vector,
// a vector of zeros for cosine) is not in the index, so an indexed search
// does not give it.

#define HNSW_M 16
#define HNSW_M0 (2 * HNSW_M)
#define HNSW_EF_CONSTRUCTION 64
#define HNSW_MAX_LEVEL 16
#define VECTOR_EF 40
// A search takes in at most this many changes itself; past that, the
// graph takes them in in the background and searches read every row
// meanwhile (rows loaded in bulk).
#define VECTOR_SYNC_INLINE 1000

// SQLite: the rows the graph proposes, bound to `:dst_nearest` (see
// `sqlite_bind`).
static _Thread_local const char *sqlite_nearest = NULL;

typedef struct HnswNode {
    int64_t id;
    int level;
    bool deleted;
    // Level 0's links are in `Hnsw.links0`; those of levels 1..level here,
    // HNSW_M + 1 each (the count first).
    int32_t *upper;
} HnswNode;

typedef struct Hnsw {
    int64_t dims;  // 0 until the first vector
    char kind;     // 'c' cosine, 'l' l2, 'i' inner product
    float *vectors;
    HnswNode *nodes;
    // HNSW_M0 + 1 per node: the count, then the links.
    int32_t *links0;
    size_t count;
    size_t capacity;
    size_t deleted;
    int32_t entry;  // -1: empty
    int top;
    // The node of each row id (open addressing; -1 empty, -2 removed).
    int64_t *keys;
    int32_t *slots;
    size_t table_size;
    size_t table_used;
    uint64_t random;
} Hnsw;

static void hnsw_init(Hnsw *hnsw, char kind) {
    memset(hnsw, 0, sizeof(Hnsw));
    hnsw->kind = kind;
    hnsw->entry = -1;
    hnsw->random = 0x9e3779b97f4a7c15ULL;
}

static void hnsw_free(Hnsw *hnsw) {
    for (size_t index = 0; index < hnsw->count; index++) {
        free(hnsw->nodes[index].upper);
    }
    free(hnsw->vectors);
    free(hnsw->nodes);
    free(hnsw->links0);
    free(hnsw->keys);
    free(hnsw->slots);
    char kind = hnsw->kind;
    hnsw_init(hnsw, kind);
}

static uint64_t hnsw_hash(int64_t id) {
    uint64_t value = (uint64_t)id * 0x9e3779b97f4a7c15ULL;
    return value ^ (value >> 29);
}

static int32_t hnsw_lookup(const Hnsw *hnsw, int64_t id) {
    if (hnsw->table_size == 0) {
        return -1;
    }
    size_t mask = hnsw->table_size - 1;
    for (size_t at = hnsw_hash(id) & mask;; at = (at + 1) & mask) {
        if (hnsw->slots[at] == -1) {
            return -1;
        }
        if (hnsw->slots[at] >= 0 && hnsw->keys[at] == id) {
            return hnsw->slots[at];
        }
    }
}

static void hnsw_table_put(Hnsw *hnsw, int64_t id, int32_t node);

static void hnsw_table_grow(Hnsw *hnsw) {
    size_t old_size = hnsw->table_size;
    int64_t *old_keys = hnsw->keys;
    int32_t *old_slots = hnsw->slots;
    hnsw->table_size = old_size == 0 ? 1024 : old_size * 2;
    hnsw->keys = malloc(hnsw->table_size * sizeof(int64_t));
    hnsw->slots = malloc(hnsw->table_size * sizeof(int32_t));
    if (hnsw->keys == NULL || hnsw->slots == NULL) {
        out_of_memory();
    }
    for (size_t at = 0; at < hnsw->table_size; at++) {
        hnsw->slots[at] = -1;
    }
    hnsw->table_used = 0;
    for (size_t at = 0; at < old_size; at++) {
        if (old_slots[at] >= 0) {
            hnsw_table_put(hnsw, old_keys[at], old_slots[at]);
        }
    }
    free(old_keys);
    free(old_slots);
}

static void hnsw_table_put(Hnsw *hnsw, int64_t id, int32_t node) {
    if ((hnsw->table_used + 1) * 2 > hnsw->table_size) {
        hnsw_table_grow(hnsw);
    }
    size_t mask = hnsw->table_size - 1;
    size_t at = hnsw_hash(id) & mask;
    while (hnsw->slots[at] >= 0 && hnsw->keys[at] != id) {
        at = (at + 1) & mask;
    }
    if (hnsw->slots[at] < 0) {
        hnsw->table_used++;
    }
    hnsw->keys[at] = id;
    hnsw->slots[at] = node;
}

static void hnsw_table_remove(Hnsw *hnsw, int64_t id) {
    if (hnsw->table_size == 0) {
        return;
    }
    size_t mask = hnsw->table_size - 1;
    for (size_t at = hnsw_hash(id) & mask; hnsw->slots[at] != -1; at = (at + 1) & mask) {
        if (hnsw->slots[at] >= 0 && hnsw->keys[at] == id) {
            hnsw->slots[at] = -2;
            return;
        }
    }
}

static inline const float *hnsw_vector(const Hnsw *hnsw, int32_t node) {
    return hnsw->vectors + (size_t)node * (size_t)hnsw->dims;
}

static inline int32_t *hnsw_links(const Hnsw *hnsw, int32_t node, int level) {
    if (level == 0) {
        return hnsw->links0 + (size_t)node * (HNSW_M0 + 1);
    }
    return hnsw->nodes[node].upper + (size_t)(level - 1) * (HNSW_M + 1);
}

// The distance the graph orders by: for cosine the vectors are kept
// normalized, so one minus their dot product; the squared distance for l2;
// the dot product negated for the inner product. Eight numbers at a time
// (GCC's and Clang's vector types: SSE or NEON, whatever the machine).
typedef float HnswLanes __attribute__((vector_size(16)));

static inline HnswLanes hnsw_lanes(const float *at) {
    HnswLanes lanes;
    memcpy(&lanes, at, sizeof lanes);
    return lanes;
}

static inline float hnsw_distance(const Hnsw *hnsw, const float *a, const float *b) {
    int64_t dims = hnsw->dims;
    HnswLanes sum0 = {0, 0, 0, 0}, sum1 = {0, 0, 0, 0};
    int64_t index = 0;
    float rest = 0;
    if (hnsw->kind == 'l') {
        for (; index + 8 <= dims; index += 8) {
            HnswLanes d0 = hnsw_lanes(a + index) - hnsw_lanes(b + index);
            HnswLanes d1 = hnsw_lanes(a + index + 4) - hnsw_lanes(b + index + 4);
            sum0 += d0 * d0;
            sum1 += d1 * d1;
        }
        for (; index < dims; index++) {
            float d = a[index] - b[index];
            rest += d * d;
        }
        HnswLanes sum = sum0 + sum1;
        return (sum[0] + sum[1]) + (sum[2] + sum[3]) + rest;
    }
    for (; index + 8 <= dims; index += 8) {
        sum0 += hnsw_lanes(a + index) * hnsw_lanes(b + index);
        sum1 += hnsw_lanes(a + index + 4) * hnsw_lanes(b + index + 4);
    }
    for (; index < dims; index++) {
        rest += a[index] * b[index];
    }
    HnswLanes sum = sum0 + sum1;
    float dot = (sum[0] + sum[1]) + (sum[2] + sum[3]) + rest;
    return hnsw->kind == 'c' ? 1 - dot : -dot;
}

// A vector as the graph keeps it, in `out` (of `dims` floats): false when
// it has no distance (zeros, for cosine) or is not finite.
static bool hnsw_prepare(char kind, const double *numbers, int64_t dims, float *out) {
    double norm = 0;
    for (int64_t index = 0; index < dims; index++) {
        if (!isfinite(numbers[index])) {
            return false;
        }
        norm += numbers[index] * numbers[index];
    }
    if (kind == 'c') {
        if (norm == 0) {
            return false;
        }
        norm = sqrt(norm);
    } else {
        norm = 1;
    }
    for (int64_t index = 0; index < dims; index++) {
        out[index] = (float)(numbers[index] / norm);
    }
    return true;
}

// ----- Searching a level ----------------------------------------------------------------

typedef struct HnswFound {
    float distance;
    int32_t node;
} HnswFound;

// A binary heap of found nodes: the nearest on top (`nearest`) or the
// farthest.
typedef struct HnswHeap {
    HnswFound *items;
    size_t count;
    size_t capacity;
    bool nearest;
} HnswHeap;

static inline bool heap_before(const HnswHeap *heap, HnswFound a, HnswFound b) {
    return heap->nearest ? a.distance < b.distance : a.distance > b.distance;
}

static void heap_push(HnswHeap *heap, HnswFound item) {
    if (heap->count == heap->capacity) {
        heap->capacity = heap->capacity == 0 ? 64 : heap->capacity * 2;
        heap->items = realloc(heap->items, heap->capacity * sizeof(HnswFound));
        if (heap->items == NULL) {
            out_of_memory();
        }
    }
    size_t at = heap->count++;
    while (at > 0) {
        size_t parent = (at - 1) / 2;
        if (!heap_before(heap, item, heap->items[parent])) {
            break;
        }
        heap->items[at] = heap->items[parent];
        at = parent;
    }
    heap->items[at] = item;
}

static HnswFound heap_pop(HnswHeap *heap) {
    HnswFound top = heap->items[0];
    HnswFound last = heap->items[--heap->count];
    size_t at = 0;
    for (;;) {
        size_t child = 2 * at + 1;
        if (child >= heap->count) {
            break;
        }
        if (child + 1 < heap->count && heap_before(heap, heap->items[child + 1], heap->items[child])) {
            child++;
        }
        if (!heap_before(heap, heap->items[child], last)) {
            break;
        }
        heap->items[at] = heap->items[child];
        at = child;
    }
    if (heap->count > 0) {
        heap->items[at] = last;
    }
    return top;
}

// The nodes a search has seen, by generation, kept by each thread.
typedef struct HnswSeen {
    uint32_t *marks;
    size_t size;
    uint32_t generation;
} HnswSeen;

static _Thread_local HnswSeen hnsw_seen = {0};

static void seen_reset(size_t count) {
    HnswSeen *seen = &hnsw_seen;
    if (seen->size < count) {
        size_t size = count < 1024 ? 1024 : count + count / 2;
        free(seen->marks);
        seen->marks = calloc(size, sizeof(uint32_t));
        if (seen->marks == NULL) {
            out_of_memory();
        }
        seen->size = size;
        seen->generation = 0;
    }
    if (++seen->generation == 0) {
        memset(seen->marks, 0, seen->size * sizeof(uint32_t));
        seen->generation = 1;
    }
}

static inline bool seen_mark(int32_t node) {
    HnswSeen *seen = &hnsw_seen;
    if (seen->marks[node] == seen->generation) {
        return false;
    }
    seen->marks[node] = seen->generation;
    return true;
}

// The `ef` nodes nearest to `query` that a greedy search of `level` finds
// from `entries`, in `results` (a farthest-on-top heap, emptied first).
// Deleted nodes are walked through but not given when `live_only`.
static void hnsw_search_level(const Hnsw *hnsw, const float *query, const HnswFound *entries,
                              size_t entry_count, size_t ef, int level, bool live_only,
                              HnswHeap *results) {
    HnswHeap candidates = {.nearest = true};
    results->count = 0;
    results->nearest = false;
    seen_reset(hnsw->count);
    for (size_t index = 0; index < entry_count; index++) {
        seen_mark(entries[index].node);
        heap_push(&candidates, entries[index]);
        if (!live_only || !hnsw->nodes[entries[index].node].deleted) {
            heap_push(results, entries[index]);
        }
    }
    while (results->count > ef) {
        heap_pop(results);
    }
    while (candidates.count > 0) {
        HnswFound nearest = heap_pop(&candidates);
        if (results->count >= ef && nearest.distance > results->items[0].distance) {
            break;
        }
        const int32_t *links = hnsw_links(hnsw, nearest.node, level);
        int32_t link_count = links[0];
        for (int32_t index = 1; index <= link_count; index++) {
            int32_t next = links[index];
            if (!seen_mark(next)) {
                continue;
            }
            float distance = hnsw_distance(hnsw, query, hnsw_vector(hnsw, next));
            if (results->count < ef || distance < results->items[0].distance) {
                HnswFound found = {distance, next};
                heap_push(&candidates, found);
                if (!live_only || !hnsw->nodes[next].deleted) {
                    heap_push(results, found);
                    if (results->count > ef) {
                        heap_pop(results);
                    }
                }
            }
        }
    }
    free(candidates.items);
}

static int hnsw_compare_found(const void *a, const void *b) {
    float x = ((const HnswFound *)a)->distance;
    float y = ((const HnswFound *)b)->distance;
    return x < y ? -1 : x > y;
}

// Picks at most `most` neighbours of a node among `found` (sorted nearest
// first, in place): the paper's heuristic, which keeps a candidate only
// when it is nearer to the node than to every neighbour kept, so links
// reach in every direction; the nearest of those left out fill the rest.
static size_t hnsw_select(const Hnsw *hnsw, HnswFound *found, size_t count, size_t most) {
    qsort(found, count, sizeof(HnswFound), hnsw_compare_found);
    if (count <= most) {
        return count;
    }
    HnswFound *kept = malloc(most * sizeof(HnswFound));
    HnswFound *left = malloc(count * sizeof(HnswFound));
    if (kept == NULL || left == NULL) {
        out_of_memory();
    }
    size_t kept_count = 0;
    size_t left_count = 0;
    for (size_t index = 0; index < count && kept_count < most; index++) {
        bool good = true;
        const float *vector = hnsw_vector(hnsw, found[index].node);
        for (size_t other = 0; other < kept_count; other++) {
            if (hnsw_distance(hnsw, vector, hnsw_vector(hnsw, kept[other].node)) <
                found[index].distance) {
                good = false;
                break;
            }
        }
        if (good) {
            kept[kept_count++] = found[index];
        } else {
            left[left_count++] = found[index];
        }
    }
    for (size_t index = 0; index < left_count && kept_count < most; index++) {
        kept[kept_count++] = left[index];
    }
    memcpy(found, kept, kept_count * sizeof(HnswFound));
    free(kept);
    free(left);
    return kept_count;
}

// Links `node` to `neighbour` at `level`, choosing again among the
// neighbour's links when it has too many.
static void hnsw_link_back(Hnsw *hnsw, int32_t neighbour, int32_t node, int level) {
    int32_t *links = hnsw_links(hnsw, neighbour, level);
    int32_t most = level == 0 ? HNSW_M0 : HNSW_M;
    for (int32_t index = 1; index <= links[0]; index++) {
        if (links[index] == node) {
            return;
        }
    }
    if (links[0] < most) {
        links[++links[0]] = node;
        return;
    }
    HnswFound found[HNSW_M0 + 1];
    const float *vector = hnsw_vector(hnsw, neighbour);
    size_t count = 0;
    for (int32_t index = 1; index <= links[0]; index++) {
        found[count].node = links[index];
        found[count].distance = hnsw_distance(hnsw, vector, hnsw_vector(hnsw, links[index]));
        count++;
    }
    found[count].node = node;
    found[count].distance = hnsw_distance(hnsw, vector, hnsw_vector(hnsw, node));
    count++;
    size_t kept = hnsw_select(hnsw, found, count, (size_t)most);
    links[0] = (int32_t)kept;
    for (size_t index = 0; index < kept; index++) {
        links[index + 1] = found[index].node;
    }
}

static int hnsw_random_level(Hnsw *hnsw) {
    // xorshift64*; level = floor(-ln(u) / ln(M)).
    hnsw->random ^= hnsw->random >> 12;
    hnsw->random ^= hnsw->random << 25;
    hnsw->random ^= hnsw->random >> 27;
    uint64_t bits = hnsw->random * 2685821657736338717ULL;
    double unit = ((double)(bits >> 11) + 0.5) / 9007199254740992.0;
    int level = (int)(-log(unit) / log((double)HNSW_M));
    return level > HNSW_MAX_LEVEL ? HNSW_MAX_LEVEL : level;
}

// Takes `id` out of the graph: its node stays, marked deleted, as a way
// through for searches, until the graph is built again.
static void hnsw_remove(Hnsw *hnsw, int64_t id) {
    int32_t node = hnsw_lookup(hnsw, id);
    if (node < 0) {
        return;
    }
    hnsw->nodes[node].deleted = true;
    hnsw->deleted++;
    hnsw_table_remove(hnsw, id);
}

// Puts the row `id` with this vector in the graph (in place of the one it
// had). A vector of other dimensions than the graph's, or with no distance,
// leaves the row out.
static void hnsw_add(Hnsw *hnsw, int64_t id, const double *numbers, int64_t dims) {
    hnsw_remove(hnsw, id);
    if (hnsw->dims == 0) {
        hnsw->dims = dims;
    }
    if (dims != hnsw->dims || dims <= 0) {
        return;
    }
    if (hnsw->count == hnsw->capacity) {
        size_t capacity = hnsw->capacity == 0 ? 1024 : hnsw->capacity * 2;
        hnsw->vectors = realloc(hnsw->vectors, capacity * (size_t)dims * sizeof(float));
        hnsw->nodes = realloc(hnsw->nodes, capacity * sizeof(HnswNode));
        hnsw->links0 = realloc(hnsw->links0, capacity * (HNSW_M0 + 1) * sizeof(int32_t));
        if (hnsw->vectors == NULL || hnsw->nodes == NULL || hnsw->links0 == NULL) {
            out_of_memory();
        }
        hnsw->capacity = capacity;
    }
    int32_t node = (int32_t)hnsw->count;
    float *vector = hnsw->vectors + (size_t)node * (size_t)dims;
    if (!hnsw_prepare(hnsw->kind, numbers, dims, vector)) {
        return;
    }
    int level = hnsw_random_level(hnsw);
    HnswNode *entry = &hnsw->nodes[node];
    entry->id = id;
    entry->level = level;
    entry->deleted = false;
    entry->upper = NULL;
    if (level > 0) {
        entry->upper = calloc((size_t)level * (HNSW_M + 1), sizeof(int32_t));
        if (entry->upper == NULL) {
            out_of_memory();
        }
    }
    hnsw->links0[(size_t)node * (HNSW_M0 + 1)] = 0;
    hnsw->count++;
    hnsw_table_put(hnsw, id, node);
    if (hnsw->entry < 0) {
        hnsw->entry = node;
        hnsw->top = level;
        return;
    }
    HnswFound current = {hnsw_distance(hnsw, vector, hnsw_vector(hnsw, hnsw->entry)), hnsw->entry};
    // Down the levels above the node's, greedily.
    for (int at = hnsw->top; at > level; at--) {
        bool moved = true;
        while (moved) {
            moved = false;
            const int32_t *links = hnsw_links(hnsw, current.node, at);
            for (int32_t index = 1; index <= links[0]; index++) {
                float distance = hnsw_distance(hnsw, vector, hnsw_vector(hnsw, links[index]));
                if (distance < current.distance) {
                    current.distance = distance;
                    current.node = links[index];
                    moved = true;
                }
            }
        }
    }
    HnswHeap results = {0};
    HnswFound *entries = malloc(sizeof(HnswFound));
    size_t entry_count = 1;
    if (entries == NULL) {
        out_of_memory();
    }
    entries[0] = current;
    for (int at = level < hnsw->top ? level : hnsw->top; at >= 0; at--) {
        hnsw_search_level(hnsw, vector, entries, entry_count, HNSW_EF_CONSTRUCTION, at, false,
                          &results);
        free(entries);
        entry_count = results.count;
        entries = malloc((entry_count > 0 ? entry_count : 1) * sizeof(HnswFound));
        if (entries == NULL) {
            out_of_memory();
        }
        memcpy(entries, results.items, entry_count * sizeof(HnswFound));
        HnswFound *chosen = malloc((entry_count > 0 ? entry_count : 1) * sizeof(HnswFound));
        if (chosen == NULL) {
            out_of_memory();
        }
        memcpy(chosen, entries, entry_count * sizeof(HnswFound));
        size_t most = at == 0 ? HNSW_M0 : HNSW_M;
        size_t kept = hnsw_select(hnsw, chosen, entry_count, most);
        int32_t *links = hnsw_links(hnsw, node, at);
        links[0] = (int32_t)kept;
        for (size_t index = 0; index < kept; index++) {
            links[index + 1] = chosen[index].node;
        }
        for (size_t index = 0; index < kept; index++) {
            hnsw_link_back(hnsw, chosen[index].node, node, at);
        }
        free(chosen);
    }
    free(entries);
    free(results.items);
    if (level > hnsw->top) {
        hnsw->top = level;
        hnsw->entry = node;
    }
}

// The ids of the (at most) `ef` rows nearest to `numbers`, nearest first,
// in `ids` (allocated by the caller, `ef` of them); how many.
static size_t hnsw_search(const Hnsw *hnsw, const double *numbers, int64_t dims, size_t ef,
                          int64_t *ids) {
    if (hnsw->entry < 0 || dims != hnsw->dims || hnsw->count == hnsw->deleted) {
        return 0;
    }
    float *query = malloc((size_t)dims * sizeof(float));
    if (query == NULL) {
        out_of_memory();
    }
    if (!hnsw_prepare(hnsw->kind, numbers, dims, query)) {
        free(query);
        return 0;
    }
    HnswFound current = {hnsw_distance(hnsw, query, hnsw_vector(hnsw, hnsw->entry)), hnsw->entry};
    for (int at = hnsw->top; at > 0; at--) {
        bool moved = true;
        while (moved) {
            moved = false;
            const int32_t *links = hnsw_links(hnsw, current.node, at);
            for (int32_t index = 1; index <= links[0]; index++) {
                float distance = hnsw_distance(hnsw, query, hnsw_vector(hnsw, links[index]));
                if (distance < current.distance) {
                    current.distance = distance;
                    current.node = links[index];
                    moved = true;
                }
            }
        }
    }
    HnswHeap results = {0};
    hnsw_search_level(hnsw, query, &current, 1, ef, 0, true, &results);
    size_t count = results.count;
    // Farthest on top: popped farthest first.
    for (size_t index = count; index > 0; index--) {
        ids[index - 1] = hnsw->nodes[heap_pop(&results).node].id;
    }
    free(results.items);
    free(query);
    return count;
}

// ----- The indexes of a database ---------------------------------------------------------

// One indexed vector column, and the graph the program keeps of it.
typedef struct VectorIndex {
    char *table;
    char *column;
    char kind;
    pthread_rwlock_t lock;
    // Whether the graph was built (from every row), and the last change
    // it took in, as the driver counts changes (a sequence number on
    // SQLite, a stream entry on Redis, a resume token on MongoDB).
    bool built;
    int64_t seen;
    char *seen_text;
    Hnsw graph;
    // MongoDB: a connection of the index's own, reading the collection's
    // change stream through `cursor`, one search at a time (`syncing`).
    void *stream;
    int64_t cursor;
    pthread_mutex_t syncing;
    // Whether a thread is building the graph (`vector_index_build_later`,
    // sql.c), holding `syncing`.
    _Atomic bool building;
} VectorIndex;

typedef struct VectorIndexes {
    VectorIndex *items;
    size_t count;
} VectorIndexes;

static char vector_kind_letter(const char *word) {
    return strcmp(word, "l2") == 0 ? 'l' : strcmp(word, "inner_product") == 0 ? 'i' : 'c';
}

// The indexed vector columns of a schema's text: lines `table column kind`.
static VectorIndexes *vector_indexes_parse(const char *text) {
    VectorIndexes *indexes = allocate_bytes(sizeof(VectorIndexes));
    memset(indexes, 0, sizeof(VectorIndexes));
    char *copy = copy_text(text);
    char **lines = NULL;
    size_t count = split_in_place(copy, '\n', &lines);
    for (size_t index = 0; index < count; index++) {
        char *words[3] = {0};
        int found = 0;
        char *cursor = lines[index];
        while (found < 3 && cursor != NULL && *cursor != '\0') {
            words[found++] = cursor;
            char *space = strchr(cursor, ' ');
            if (space != NULL) {
                *space = '\0';
                cursor = space + 1;
            } else {
                cursor = NULL;
            }
        }
        if (found < 3) {
            continue;
        }
        indexes->items = realloc(indexes->items, (indexes->count + 1) * sizeof(VectorIndex));
        if (indexes->items == NULL) {
            out_of_memory();
        }
        VectorIndex *item = &indexes->items[indexes->count++];
        memset(item, 0, sizeof(VectorIndex));
        item->table = copy_text(words[0]);
        item->column = copy_text(words[1]);
        item->kind = vector_kind_letter(words[2]);
        pthread_rwlock_init(&item->lock, NULL);
        pthread_mutex_init(&item->syncing, NULL);
        hnsw_init(&item->graph, item->kind);
    }
    free(lines);
    free(copy);
    return indexes;
}

static VectorIndex *vector_index_find(VectorIndexes *indexes, const char *table,
                                      const char *column, char kind) {
    if (indexes == NULL) {
        return NULL;
    }
    for (size_t index = 0; index < indexes->count; index++) {
        VectorIndex *item = &indexes->items[index];
        if (item->kind == kind && strcmp(item->table, table) == 0 &&
            strcmp(item->column, column) == 0) {
            return item;
        }
    }
    return NULL;
}

// Takes a row's vector (as text, NULL for none) into the graph.
static void vector_index_take(Hnsw *graph, int64_t id, const char *text, size_t length) {
    if (text == NULL) {
        hnsw_remove(graph, id);
        return;
    }
    static _Thread_local double *numbers = NULL;
    static _Thread_local size_t room = 0;
    int64_t dims = vector_numbers_in(text, length, &numbers, &room);
    if (dims <= 0) {
        hnsw_remove(graph, id);
        return;
    }
    hnsw_add(graph, id, numbers, dims);
}

// Whether the graph holds so many deleted nodes that it is better built
// again.
static bool vector_index_worn(const VectorIndex *index) {
    return index->graph.deleted > 1024 && index->graph.deleted * 2 > index->graph.count;
}

// How many rows a search proposes, for a statement wanting `wanted` rows,
// the `round`th time it is tried (0 first).
static size_t vector_ef(int64_t wanted, int round) {
    static _Atomic long least = 0;
    long base = atomic_load_explicit(&least, memory_order_relaxed);
    if (base == 0) {
        // `DESTRIER_VECTOR_EF` changes it, to weigh speed against recall.
        const char *text = getenv("DESTRIER_VECTOR_EF");
        base = text != NULL && atol(text) > 0 ? atol(text) : VECTOR_EF;
        atomic_store_explicit(&least, base, memory_order_relaxed);
    }
    size_t ef = wanted * 2 > base ? (size_t)wanted * 2 : (size_t)base;
    for (int index = 0; index < round; index++) {
        ef *= 8;
    }
    return ef;
}

// ----- Reading a search in a statement -------------------------------------------------

// What the end of a statement says of a search by an indexed column:
// `ORDER BY destrier_vector_distance(<column>, $N, '<kind>')... LIMIT n
// [OFFSET m]`.
typedef struct VectorSearch {
    // The column as written (`"embedding"`, `"doc"."embedding"`), its
    // qualifier (empty or `"doc".`) and its name.
    char qualifier[160];
    char column[128];
    char kind;
    long parameter;
    int64_t limit;
    int64_t offset;
    // Where `ORDER BY` starts, and the top-level `WHERE` (or -1).
    size_t order_at;
    long where_at;
    char table[128];
} VectorSearch;

// Reads a quoted name `"name"` at `text`, into `out`; the bytes read (0: none).
static size_t read_quoted(const char *text, char *out, size_t room) {
    if (text[0] != '"') {
        return 0;
    }
    size_t used = 0;
    size_t at = 1;
    for (;;) {
        if (text[at] == '\0') {
            return 0;
        }
        if (text[at] == '"') {
            if (text[at + 1] == '"') {
                at++;
            } else {
                break;
            }
        }
        if (used + 1 >= room) {
            return 0;
        }
        out[used++] = text[at++];
    }
    out[used] = '\0';
    return at + 1;
}

// Finds `word` (with spaces around it) at the top level of `text`: outside
// brackets, quotes and strings. From `from`; -1 when not there.
static long top_level_find(const char *text, size_t from, const char *word) {
    int depth = 0;
    size_t length = strlen(word);
    for (size_t at = 0; text[at] != '\0'; at++) {
        char c = text[at];
        if (c == '\'' || c == '"') {
            at++;
            while (text[at] != '\0' && !(text[at] == c && text[at + 1] != c)) {
                at += text[at] == c ? 2 : 1;
            }
            if (text[at] == '\0') {
                return -1;
            }
            continue;
        }
        if (c == '(') {
            depth++;
        } else if (c == ')') {
            depth--;
        } else if (depth == 0 && at >= from && strncmp(text + at, word, length) == 0) {
            return (long)at;
        }
    }
    return -1;
}

// Whether `statement` (SQLite's, or the neutral SQL) is a search a vector
// index can serve, read into `search`.
static bool vector_search_read(const char *statement, VectorSearch *search) {
    memset(search, 0, sizeof(VectorSearch));
    if (strncmp(statement, "SELECT ", 7) != 0 || strchr(statement, '\x1d') != NULL) {
        return false;
    }
    long order = top_level_find(statement, 0, " ORDER BY destrier_vector_distance(");
    if (order < 0 || top_level_find(statement, 0, " GROUP BY ") >= 0 ||
        top_level_find(statement, 0, " UNION ") >= 0 ||
        top_level_find(statement, (size_t)order + 1, " ORDER BY ") >= 0) {
        return false;
    }
    // FROM "table"
    long from = top_level_find(statement, 0, " FROM ");
    if (from < 0 || from > order) {
        return false;
    }
    const char *cursor = statement + from + 6;
    size_t used = read_quoted(cursor, search->table, sizeof search->table);
    if (used == 0) {
        return false;
    }
    char alias[128];
    strcpy(alias, search->table);
    cursor += used;
    if (strncmp(cursor, " AS ", 4) == 0) {
        size_t more = read_quoted(cursor + 4, alias, sizeof alias);
        if (more == 0) {
            return false;
        }
    }
    // The column, quoted, maybe qualified.
    cursor = statement + order + strlen(" ORDER BY destrier_vector_distance(");
    char first[128];
    used = read_quoted(cursor, first, sizeof first);
    if (used == 0) {
        return false;
    }
    if (cursor[used] == '.') {
        if (strcmp(first, alias) != 0) {
            return false;
        }
        size_t more = read_quoted(cursor + used + 1, search->column, sizeof search->column);
        if (more == 0) {
            return false;
        }
        snprintf(search->qualifier, sizeof search->qualifier, "%.*s.", (int)used, cursor);
        used += 1 + more;
    } else {
        strcpy(search->column, first);
    }
    cursor += used;
    // , $N, 'kind')
    if (strncmp(cursor, ", $", 3) != 0) {
        return false;
    }
    char *end = NULL;
    search->parameter = strtol(cursor + 3, &end, 10);
    if (search->parameter < 1 || strncmp(end, ", '", 3) != 0) {
        return false;
    }
    cursor = end + 3;
    const char *quote = strchr(cursor, '\'');
    if (quote == NULL || quote[1] != ')') {
        return false;
    }
    char word[24];
    size_t word_length = (size_t)(quote - cursor);
    if (word_length >= sizeof word) {
        return false;
    }
    memcpy(word, cursor, word_length);
    word[word_length] = '\0';
    search->kind = vector_kind_letter(word);
    // ... LIMIT n [OFFSET m], at the end.
    long limit = top_level_find(statement, (size_t)order, " LIMIT ");
    if (limit < 0) {
        return false;
    }
    search->limit = strtoll(statement + limit + 7, &end, 10);
    if (search->limit <= 0) {
        return false;
    }
    if (strncmp(end, " OFFSET ", 8) == 0) {
        search->offset = strtoll(end + 8, &end, 10);
    }
    if (*end != '\0' || search->offset < 0 || search->limit > 100000) {
        return false;
    }
    search->order_at = (size_t)order;
    search->where_at = top_level_find(statement, 0, " WHERE ");
    if (search->where_at > order) {
        search->where_at = -1;
    }
    return true;
}

// The statement with a condition keeping only the rows `condition` names
// (put in for the rows the graph proposes): `WHERE (<conditions>) AND
// <condition>`.
static char *vector_search_narrowed(const char *statement, const VectorSearch *search,
                                    const char *condition) {
    Text text = {0};
    if (search->where_at >= 0) {
        text_add(&text, statement, (size_t)search->where_at);
        text_add_c(&text, " WHERE (");
        size_t start = (size_t)search->where_at + 7;
        text_add(&text, statement + start, search->order_at - start);
        text_add_c(&text, ") AND ");
    } else {
        text_add(&text, statement, search->order_at);
        text_add_c(&text, " WHERE ");
    }
    text_add_c(&text, condition);
    text_add_c(&text, statement + search->order_at);
    return text.bytes;
}

// ----- Running a search ----------------------------------------------------------------

// MongoDB, Redis: the rows the graph proposes, for `destrier_nearest(id)`
// in the statement narrowed (see `vector_search_run`).
static _Thread_local const int64_t *vector_nearest = NULL;
static _Thread_local size_t vector_nearest_count = 0;

static bool vector_nearest_has(int64_t id) {
    for (size_t at = 0; at < vector_nearest_count; at++) {
        if (vector_nearest[at] == id) {
            return true;
        }
    }
    return false;
}

// Runs the narrowed statement (the rows proposed are in `vector_nearest`).
typedef char *(*VectorRun)(void *context, const char *narrowed, Cells *cells, int64_t *columns,
                           int64_t *changed);

// Runs a search on the rows the graph proposes, and the rows `extra`
// (changed since the graph took in changes), asking the graph for more
// rows while the statement's conditions leave fewer than its limit. False
// when even the most it asks for are too few: the statement then runs as
// it is, on every row.
static bool vector_search_run(Database *database, VectorIndex *index, const VectorSearch *search,
                              const double *numbers, int64_t dims, const int64_t *extra,
                              size_t extra_count, const char *narrowed, VectorRun run,
                              void *context, Cells *cells, int64_t *columns, int64_t *changed,
                              char **failure) {
    int64_t wanted = search->limit + search->offset;
    size_t start = cells->count;
    bool served = false;
    for (int round = 0; round < 3 && !served; round++) {
        size_t ef = vector_ef(wanted, round);
        int64_t *ids = malloc((ef + extra_count + 1) * sizeof(int64_t));
        if (ids == NULL) {
            out_of_memory();
        }
        pthread_rwlock_rdlock(&index->lock);
        size_t found = hnsw_search(&index->graph, numbers, dims, ef, ids);
        pthread_rwlock_unlock(&index->lock);
        if (extra_count > 0) {
            memcpy(ids + found, extra, extra_count * sizeof(int64_t));
        }
        if (sql_log()) {
            fprintf(stderr, "sql %s: the vector index of %s.%s proposes %zu rows: %s\n",
                    database->name, index->table, index->column, found + extra_count, narrowed);
        }
        // Back to the rows before this try.
        while (cells->count > start) {
            destrier_release(cells->items[--cells->count]);
        }
        vector_nearest = ids;
        vector_nearest_count = found + extra_count;
        *failure = run(context, narrowed, cells, columns, changed);
        vector_nearest = NULL;
        vector_nearest_count = 0;
        free(ids);
        if (*failure != NULL) {
            return true;
        }
        int64_t rows = *columns > 0 ? (int64_t)(cells->count - start) / *columns : 0;
        // Enough rows, or the graph had no more to propose.
        served = rows >= search->limit || found < ef;
    }
    if (!served) {
        while (cells->count > start) {
            destrier_release(cells->items[--cells->count]);
        }
    }
    return served;
}

// The vector searched for, the statement's parameter: false when it is not
// one.
static bool vector_search_query(const VectorSearch *search, List *parameters, double **numbers,
                                int64_t *dims) {
    static _Thread_local double *kept = NULL;
    static _Thread_local size_t room = 0;
    if (parameters == NULL || search->parameter > parameters->length) {
        return false;
    }
    String *value;
    memcpy(&value, parameters->data + (search->parameter - 1) * sizeof(String *),
           sizeof(String *));
    if (value->bytes[0] != 'v') {
        return false;
    }
    *dims = vector_numbers_in(value->bytes + 1, (size_t)value->length - 1, &kept, &room);
    *numbers = kept;
    return *dims > 0;
}
