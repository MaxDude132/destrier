// Atomic blocks, stores, and the resources of `with` blocks.
// Part of the runtime of every program: see runtime.c.

// ----- Console and files -----------------------------------------------------

// ----- Atomic groups -----------------------------------------------------------
//
// `atomic { ... }` runs its body with a group: files it writes go to a
// temporary file next to the target, and what it prints is held. When the
// body succeeds the temporary files are renamed into place and the text is
// printed; when it fails they are removed and the text dropped. Groups nest:
// an inner group that succeeds hands what it holds to the outer one. A body
// runs on one thread (blocks inside it are not split over the pool), so the
// group is per thread.

typedef struct Staged {
    char *target;
    char *normalized;
    char *temporary;
    // Deleted inside the group: the temporary file does not exist, and
    // the target is removed when the outermost group succeeds.
    bool deleted;
    struct Staged *next;
} Staged;

typedef struct HeldLog {
    // The file the line is appended to; NULL for standard error.
    char *path;
    char *text;
    size_t length;
    struct HeldLog *next;
} HeldLog;

typedef struct Group {
    struct Group *parent;
    Staged *files;
    // Folders the group created, removed again (when empty) if it fails.
    char **folders;
    size_t folder_count;
    // Folders the group deleted with everything in them (`delete_folder`),
    // removed when the outermost group succeeds.
    char **deleted_folders;
    size_t deleted_folder_count;
    char *printed;
    size_t printed_length;
    size_t printed_capacity;
    // Log lines for a file, held like printed text (lines for standard
    // output and standard error go with it, in `printed`).
    struct HeldLog *logs;
    // Database transactions and savepoints the group opened (sql.c).
    void *transactions;
    // The databases the group's block may write, by name, each followed by
    // a line break, or "*" when the compiler cannot tell (a literal string).
    const String *writes;
    // What the group read from and wrote to stores (`store` declarations),
    // in order: the writes are made when the outermost group succeeds, if
    // nothing it read has changed since (see "Stores").
    struct StoreRead *store_reads;
    struct StoreChange *store_changes;
    struct StoreChange **store_changes_end;
    // Set while the outermost group holds the stores' lock between checking
    // what it read and making its writes.
    bool stores_locked;
    // The outermost group's place among those writing to stores (see
    // "Running alone" under "Stores"): counted as writing, running alone,
    // or bound to run again because one runs alone.
    bool store_writer;
    bool store_alone;
    bool store_doomed;
} Group;

static void log_put(const char *path, const char *text, size_t length);
static void log_pass_on(Group *group);
static void log_drop(Group *group);

static _Thread_local Group *current_group = NULL;

// Set when a statement of the thread's outermost atomic group fails because
// its transaction conflicts with another (Postgres SQLSTATE 40001 or
// 40P01): the group's block then runs again, up to ATOMIC_TRIES times.
static _Thread_local bool atomic_conflict = false;
#define ATOMIC_TRIES 5
// The tries of a group whose Redis keys other clients changed (redis.c).
#define REDIS_TRIES 100
// Set while an outermost group runs again after a conflict: its Postgres
// transaction then runs alone (sql.c), so that it cannot conflict again.
static _Thread_local bool atomic_retrying = false;

// ----- Stores --------------------------------------------------------------------
//
// A `store Visits: Int (limit = 1000)` declaration keeps values of one type
// by text key, in the program's memory, shared by everything that runs
// (every request of a server). Values never change, so a store holds the
// objects themselves, counted: `get` hands out another reference.
//
// Outside any atomic group, `put` and `forget` happen at once, and `change`
// is a compare-and-swap of the object the step started from (the generated
// code tries again when another write came first). Inside a group (every
// request handler is one), reads see the group's own writes first, and the
// writes are held: when the outermost group succeeds, it checks under the
// stores' lock that every key it read still holds the very object it read
// (or still none); if so it makes its writes, else the group runs again,
// like a database transaction that conflicted. A group that wrote nothing
// to stores checks nothing.
//
// Each store keeps its keys in a hash table and in the order they were
// last used, so that a store with a limit drops the least recently used
// key when a new one would go over it. A key past its expiry counts as
// absent and is removed when met, and now and then by a sweep.

typedef struct StoreEntry {
    char *key;
    size_t key_length;
    uint64_t hash;
    void *value;
    // Monotonic nanoseconds after which the key is gone; 0 for never.
    int64_t expires;
    struct StoreEntry *next_in_bucket;
    // Most recently used first.
    struct StoreEntry *newer;
    struct StoreEntry *older;
} StoreEntry;

typedef struct Store {
    char *name;
    int64_t limit;  // 0 for none
    StoreEntry **buckets;
    size_t bucket_count;
    size_t count;
    StoreEntry *newest;
    StoreEntry *oldest;
    uint64_t writes;
    // Whether a key was ever written with an expiry: else there is nothing
    // to look for among the keys.
    bool expires;
    struct Store *next;
} Store;

typedef struct StoreRead {
    Store *store;
    // The object read (counted), or NULL for none.
    void *value;
    struct StoreRead *next;
    size_t key_length;
    char key[];
} StoreRead;

typedef struct StoreChange {
    Store *store;
    // The new object (counted), or NULL for a `forget`.
    void *value;
    // As in StoreEntry; -1 keeps the expiry the key has.
    int64_t expires;
    struct StoreChange *next;
    size_t key_length;
    char key[];
} StoreChange;

// One lock for every store: held only for a lookup or a few writes, and
// while an outermost group checks its reads and makes its writes.
// Held so shortly that a thread meeting another waits awake for a moment
// (glibc) before it sleeps: sleeping and being woken cost more than the
// whole wait.
#ifdef PTHREAD_ADAPTIVE_MUTEX_INITIALIZER_NP
static pthread_mutex_t stores_lock = PTHREAD_ADAPTIVE_MUTEX_INITIALIZER_NP;
#else
static pthread_mutex_t stores_lock = PTHREAD_MUTEX_INITIALIZER;
#endif
static Store *stores = NULL;

// Running alone. Many requests changing one key (a counter every request
// bumps) can keep meeting: each check finds that another wrote first, and
// a request could run again and again until it gave up (a panic, a 500
// and a closed connection). So a group that ran again STORE_TRIES times
// because of the stores runs alone, as a database transaction does after a
// conflict: it waits, before it begins, for those writing to stores to
// end, and while it runs no other group's store writes are made. A group
// that comes to write to a store meanwhile goes on, but runs again at its
// end (and first waits for the one alone, holding nothing). A group running
// alone meets nobody, so it gets through on its next try. The tries before
// that are not alone, as waiting for the others and making them run again
// costs more than meeting now and then. Groups that only read stores never
// run again because of them and take no part in this.
#define STORE_TRIES 2
static pthread_mutex_t stores_alone_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t stores_alone_changed = PTHREAD_COND_INITIALIZER;
// Outermost groups that wrote to a store and have not ended, plus
// STORES_ALONE while a group runs alone (or waits for the writers to end,
// to). Set and cleared with the lock held; writers come and go without it.
#define STORES_ALONE ((int64_t)1 << 62)
static _Atomic int64_t stores_writers = 0;
// Set when the thread's outermost group runs again because of the stores:
// whether its next try waits for a group running alone, or runs alone.
static _Thread_local enum { STORES_FREELY, STORES_AFTER, STORES_BY_ITSELF } store_next_try;

static Group *outermost_group(Group *group) {
    while (group->parent != NULL) {
        group = group->parent;
    }
    return group;
}

// The start of a thread's outermost group: alone, after tries that met
// others on the stores.
static void store_group_begin(Group *group) {
    if (store_next_try == STORES_FREELY) {
        return;
    }
    bool alone = store_next_try == STORES_BY_ITSELF;
    store_next_try = STORES_FREELY;
    if (!alone && atomic_load(&stores_writers) < STORES_ALONE) {
        return;
    }
    pthread_mutex_lock(&stores_alone_lock);
    while (atomic_load(&stores_writers) >= STORES_ALONE) {
        pthread_cond_wait(&stores_alone_changed, &stores_alone_lock);
    }
    if (alone) {
        atomic_fetch_add(&stores_writers, STORES_ALONE);
        while (atomic_load(&stores_writers) != STORES_ALONE) {
            pthread_cond_wait(&stores_alone_changed, &stores_alone_lock);
        }
        group->store_alone = true;
    }
    pthread_mutex_unlock(&stores_alone_lock);
}

// One writer fewer: a group about to run alone may wait for that.
static void store_writer_leaves(void) {
    if (atomic_fetch_sub(&stores_writers, 1) > STORES_ALONE) {
        pthread_mutex_lock(&stores_alone_lock);
        pthread_cond_broadcast(&stores_alone_changed);
        pthread_mutex_unlock(&stores_alone_lock);
    }
}

// A group writes to a store: it counts as writing, unless one runs alone,
// in which case it will run again.
static void store_group_writes(Group *group) {
    Group *outermost = outermost_group(group);
    if (outermost->store_writer || outermost->store_alone || outermost->store_doomed) {
        return;
    }
    if (atomic_fetch_add(&stores_writers, 1) >= STORES_ALONE) {
        store_writer_leaves();
        outermost->store_doomed = true;
    } else {
        outermost->store_writer = true;
    }
}

// The thread's outermost group ended (its writes made or dropped).
static void store_group_leave(Group *group) {
    if (group->store_writer) {
        store_writer_leaves();
        group->store_writer = false;
    }
    if (group->store_alone) {
        pthread_mutex_lock(&stores_alone_lock);
        atomic_fetch_sub(&stores_writers, STORES_ALONE);
        pthread_cond_broadcast(&stores_alone_changed);
        pthread_mutex_unlock(&stores_alone_lock);
        group->store_alone = false;
    }
}

static int64_t store_clock(void) {
    struct timespec time;
    clock_gettime(CLOCK_MONOTONIC, &time);
    return (int64_t)time.tv_sec * 1000000000 + time.tv_nsec;
}

static uint64_t store_hash(const char *key, size_t length) {
    uint64_t hash = 1469598103934665603ULL;
    for (size_t index = 0; index < length; index++) {
        hash = (hash ^ (unsigned char)key[index]) * 1099511628211ULL;
    }
    return hash;
}

// A number the generated code gives as an Int: a limit, or an expiry in
// nanoseconds. A big one counts as very large.
static int64_t store_number(int64_t word) {
    if (is_small(word)) {
        return small_value(word);
    }
    return INT64_MAX / 4;
}

// The store of that name, made on first use. With the lock held.
static Store *store_named(const String *name, int64_t limit) {
    for (Store *store = stores; store != NULL; store = store->next) {
        if (strcmp(store->name, name->bytes) == 0) {
            return store;
        }
    }
    Store *store = allocate_bytes(sizeof(Store));
    memset(store, 0, sizeof *store);
    store->name = copy_text(name->bytes);
    int64_t most = store_number(limit);
    store->limit = most > 0 ? most : 0;
    store->bucket_count = 64;
    store->buckets = allocate_bytes(store->bucket_count * sizeof(StoreEntry *));
    memset(store->buckets, 0, store->bucket_count * sizeof(StoreEntry *));
    store->next = stores;
    stores = store;
    return store;
}

static void store_unlink_order(Store *store, StoreEntry *entry) {
    if (entry->newer != NULL) {
        entry->newer->older = entry->older;
    } else {
        store->newest = entry->older;
    }
    if (entry->older != NULL) {
        entry->older->newer = entry->newer;
    } else {
        store->oldest = entry->newer;
    }
    entry->newer = entry->older = NULL;
}

static void store_mark_used(Store *store, StoreEntry *entry) {
    if (store->newest == entry) {
        return;
    }
    if (entry->newer != NULL || entry->older != NULL || store->oldest == entry) {
        store_unlink_order(store, entry);
    }
    entry->older = store->newest;
    if (store->newest != NULL) {
        store->newest->newer = entry;
    }
    store->newest = entry;
    if (store->oldest == NULL) {
        store->oldest = entry;
    }
}

static void store_remove(Store *store, StoreEntry *entry) {
    StoreEntry **link = &store->buckets[entry->hash % store->bucket_count];
    while (*link != entry) {
        link = &(*link)->next_in_bucket;
    }
    *link = entry->next_in_bucket;
    store_unlink_order(store, entry);
    store->count--;
    destrier_release(entry->value);
    free(entry->key);
    free(entry);
}

// Reads the clock only for a key that can expire.
static bool store_expired(const StoreEntry *entry) {
    return entry->expires != 0 && entry->expires <= store_clock();
}

// The live entry of a key, or NULL; removes it when it has expired.
static StoreEntry *store_find(Store *store, const char *key, size_t length) {
    uint64_t hash = store_hash(key, length);
    for (StoreEntry *entry = store->buckets[hash % store->bucket_count]; entry != NULL;
         entry = entry->next_in_bucket) {
        if (entry->hash == hash && entry->key_length == length &&
            memcmp(entry->key, key, length) == 0) {
            if (store_expired(entry)) {
                store_remove(store, entry);
                return NULL;
            }
            return entry;
        }
    }
    return NULL;
}

static void store_grow(Store *store) {
    size_t count = store->bucket_count * 2;
    StoreEntry **buckets = allocate_bytes(count * sizeof(StoreEntry *));
    memset(buckets, 0, count * sizeof(StoreEntry *));
    for (size_t index = 0; index < store->bucket_count; index++) {
        StoreEntry *entry = store->buckets[index];
        while (entry != NULL) {
            StoreEntry *next = entry->next_in_bucket;
            entry->next_in_bucket = buckets[entry->hash % count];
            buckets[entry->hash % count] = entry;
            entry = next;
        }
    }
    free(store->buckets);
    store->buckets = buckets;
    store->bucket_count = count;
}

// Removes every expired key: once in a while, as writes go by.
static void store_sweep(Store *store) {
    if (!store->expires) {
        return;
    }
    int64_t clock = store_clock();
    StoreEntry *entry = store->oldest;
    while (entry != NULL) {
        StoreEntry *newer = entry->newer;
        if (entry->expires != 0 && entry->expires <= clock) {
            store_remove(store, entry);
        }
        entry = newer;
    }
}

// Writes `value` (taking its reference; NULL forgets the key). With the
// lock held.
static void store_write(Store *store, const char *key, size_t length, void *value,
                        int64_t expires) {
    if (expires > 0) {
        store->expires = true;
    }
    if (++store->writes % 4096 == 0) {
        store_sweep(store);
    }
    StoreEntry *entry = store_find(store, key, length);
    if (value == NULL) {
        if (entry != NULL) {
            store_remove(store, entry);
        }
        return;
    }
    if (entry != NULL) {
        destrier_release(entry->value);
        entry->value = value;
        if (expires >= 0) {
            entry->expires = expires;
        }
        store_mark_used(store, entry);
        return;
    }
    if (store->limit > 0 && store->count >= (size_t)store->limit) {
        // Expired keys go first, then the least recently used.
        store_sweep(store);
        while (store->count >= (size_t)store->limit && store->oldest != NULL) {
            store_remove(store, store->oldest);
        }
    }
    if (store->count + 1 > store->bucket_count) {
        store_grow(store);
    }
    entry = allocate_bytes(sizeof(StoreEntry));
    memset(entry, 0, sizeof *entry);
    entry->key = allocate_bytes(length + 1);
    memcpy(entry->key, key, length);
    entry->key[length] = '\0';
    entry->key_length = length;
    entry->hash = store_hash(key, length);
    entry->value = value;
    entry->expires = expires > 0 ? expires : 0;
    size_t bucket = entry->hash % store->bucket_count;
    entry->next_in_bucket = store->buckets[bucket];
    store->buckets[bucket] = entry;
    store->count++;
    store_mark_used(store, entry);
}

// An expiry in nanoseconds from now (an Int: -1 for none, -2 to keep the
// key's) as a deadline on the store's clock: 0 for none, -1 to keep.
static int64_t store_deadline(int64_t word) {
    int64_t nanoseconds = store_number(word);
    if (nanoseconds == -2) {
        return -1;
    }
    if (nanoseconds < 0) {
        return 0;
    }
    if (nanoseconds > INT64_MAX / 4) {
        nanoseconds = INT64_MAX / 4;
    }
    return store_clock() + nanoseconds;
}

static bool store_same_key(const char *key, size_t length, const char *other,
                           size_t other_length) {
    return length == other_length && memcmp(key, other, length) == 0;
}

// Lets go of every stored value, when the script ends.
static void stores_clear(void) {
    pthread_mutex_lock(&stores_lock);
    for (Store *store = stores; store != NULL; store = store->next) {
        while (store->oldest != NULL) {
            store_remove(store, store->oldest);
        }
    }
    pthread_mutex_unlock(&stores_lock);
}

// The group's own latest write to a key, its own or an enclosing group's.
static StoreChange *store_group_change(Group *group, Store *store, const String *key) {
    StoreChange *found = NULL;
    for (Group *level = group; level != NULL && found == NULL; level = level->parent) {
        for (StoreChange *change = level->store_changes; change != NULL; change = change->next) {
            if (change->store == store &&
                store_same_key(change->key, change->key_length, key->bytes, (size_t)key->length)) {
                found = change;
            }
        }
    }
    return found;
}

static bool store_group_has_read(Group *group, Store *store, const String *key) {
    for (Group *level = group; level != NULL; level = level->parent) {
        for (StoreRead *read = level->store_reads; read != NULL; read = read->next) {
            if (read->store == store &&
                store_same_key(read->key, read->key_length, key->bytes, (size_t)key->length)) {
                return true;
            }
        }
    }
    return false;
}

static void store_group_add_change(Group *group, Store *store, const String *key, void *value,
                                   int64_t expires) {
    store_group_writes(group);
    StoreChange *change = allocate_bytes(sizeof(StoreChange) + (size_t)key->length + 1);
    change->store = store;
    memcpy(change->key, key->bytes, (size_t)key->length + 1);
    change->key_length = (size_t)key->length;
    change->value = value;
    change->expires = expires;
    change->next = NULL;
    if (group->store_changes_end == NULL) {
        group->store_changes_end = &group->store_changes;
    }
    *group->store_changes_end = change;
    group->store_changes_end = &change->next;
}

// `get`: the object under the key (another reference), or NULL.
void *destrier_store_get(String *name, int64_t limit, String *key) {
    Group *group = current_group;
    if (group != NULL) {
        // One turn of the lock: the group's own changes are its thread's.
        pthread_mutex_lock(&stores_lock);
        Store *store = store_named(name, limit);
        StoreChange *change = store_group_change(group, store, key);
        if (change != NULL) {
            pthread_mutex_unlock(&stores_lock);
            destrier_retain(change->value);
            return change->value;
        }
        StoreEntry *entry = store_find(store, key->bytes, (size_t)key->length);
        void *value = entry == NULL ? NULL : entry->value;
        if (entry != NULL) {
            store_mark_used(store, entry);
        }
        destrier_retain(value);
        pthread_mutex_unlock(&stores_lock);
        if (!store_group_has_read(group, store, key)) {
            StoreRead *read = allocate_bytes(sizeof(StoreRead) + (size_t)key->length + 1);
            read->store = store;
            memcpy(read->key, key->bytes, (size_t)key->length + 1);
            read->key_length = (size_t)key->length;
            read->value = value;
            destrier_retain(value);
            read->next = group->store_reads;
            group->store_reads = read;
        }
        return value;
    }
    pthread_mutex_lock(&stores_lock);
    Store *store = store_named(name, limit);
    StoreEntry *entry = store_find(store, key->bytes, (size_t)key->length);
    void *value = NULL;
    if (entry != NULL) {
        value = entry->value;
        destrier_retain(value);
        store_mark_used(store, entry);
    }
    pthread_mutex_unlock(&stores_lock);
    return value;
}

// `put` (value: an object, whose reference the store takes) and `forget`
// (value NULL). `nanoseconds`: the expiry from now (see store_deadline).
void destrier_store_put(String *name, int64_t limit, String *key, void *value,
                        int64_t nanoseconds) {
    int64_t expires = store_deadline(nanoseconds);
    pthread_mutex_lock(&stores_lock);
    Store *store = store_named(name, limit);
    if (current_group != NULL) {
        pthread_mutex_unlock(&stores_lock);
        store_group_add_change(current_group, store, key, value, expires);
        return;
    }
    store_write(store, key->bytes, (size_t)key->length, value, expires);
    pthread_mutex_unlock(&stores_lock);
}

// `change`'s last step: writes `value` (taking its reference) if the key
// still holds `expected` (borrowed; NULL for none), and gives whether it
// did. Inside a group the write is held, and the check is made when the
// outermost group succeeds.
bool destrier_store_swap(String *name, int64_t limit, String *key, void *expected, void *value,
                         int64_t nanoseconds) {
    int64_t expires = store_deadline(nanoseconds);
    pthread_mutex_lock(&stores_lock);
    Store *store = store_named(name, limit);
    if (current_group != NULL) {
        pthread_mutex_unlock(&stores_lock);
        store_group_add_change(current_group, store, key, value, expires);
        return true;
    }
    StoreEntry *entry = store_find(store, key->bytes, (size_t)key->length);
    void *current = entry == NULL ? NULL : entry->value;
    bool same = current == expected;
    if (same) {
        store_write(store, key->bytes, (size_t)key->length, value, expires);
    }
    pthread_mutex_unlock(&stores_lock);
    if (!same) {
        destrier_release(value);
    }
    return same;
}

static void store_free_reads(StoreRead *read) {
    while (read != NULL) {
        StoreRead *next = read->next;
        destrier_release(read->value);
        free(read);
        read = next;
    }
}

static void store_free_changes(StoreChange *change) {
    while (change != NULL) {
        StoreChange *next = change->next;
        destrier_release(change->value);
        free(change);
        change = next;
    }
}

// Before the outermost group commits: when it wrote to stores, takes the
// stores' lock and checks that every key it read holds what it read. Gives
// true on a conflict (the lock is then let go).
static bool store_group_prepare(Group *group) {
    if (group->store_changes == NULL) {
        return false;
    }
    if (group->store_doomed) {
        return true;
    }
    pthread_mutex_lock(&stores_lock);
    for (StoreRead *read = group->store_reads; read != NULL; read = read->next) {
        StoreEntry *entry = store_find(read->store, read->key, read->key_length);
        void *current = entry == NULL ? NULL : entry->value;
        if (current != read->value) {
            pthread_mutex_unlock(&stores_lock);
            return true;
        }
    }
    group->stores_locked = true;
    return false;
}

// The group succeeded: an inner group hands its reads and writes to its
// parent; the outermost makes its writes.
static void store_group_done(Group *group, Group *parent) {
    if (parent != NULL) {
        if (group->store_changes != NULL) {
            if (parent->store_changes_end == NULL) {
                parent->store_changes_end = &parent->store_changes;
            }
            *parent->store_changes_end = group->store_changes;
            parent->store_changes_end = group->store_changes_end;
        }
        StoreRead *read = group->store_reads;
        while (read != NULL) {
            StoreRead *next = read->next;
            read->next = parent->store_reads;
            parent->store_reads = read;
            read = next;
        }
        return;
    }
    if (group->store_changes != NULL) {
        if (!group->stores_locked) {
            pthread_mutex_lock(&stores_lock);
        }
        StoreChange *change = group->store_changes;
        while (change != NULL) {
            StoreChange *next = change->next;
            store_write(change->store, change->key, change->key_length, change->value,
                        change->expires);
            free(change);
            change = next;
        }
        pthread_mutex_unlock(&stores_lock);
        group->stores_locked = false;
    }
    store_free_reads(group->store_reads);
    store_group_leave(group);
}

// The group failed: its writes are dropped.
static void store_group_abort(Group *group) {
    if (group->stores_locked) {
        pthread_mutex_unlock(&stores_lock);
        group->stores_locked = false;
    }
    store_free_changes(group->store_changes);
    store_free_reads(group->store_reads);
    if (group->parent == NULL) {
        store_group_leave(group);
    }
}


// Programs that use the `sql` module are built with sql.c, which ends the
// group's database transactions; other programs have none.
#ifdef DESTRIER_SQL
static bool sql_group_commit(Group *group);
static void sql_group_abort(Group *group);
#else
static bool sql_group_commit(Group *group) {
    (void)group;
    return false;
}
static void sql_group_abort(Group *group) {
    (void)group;
}
#endif
// Programs that use the `server` module are built with server.c, where the
// handlers of concurrent requests claim the files they write, in the order
// the requests arrived (see there), and publishes wait for the group to
// commit.
#ifdef DESTRIER_SERVER
static bool server_claim(const char *normalized);
static bool server_must_retry(void);
static void server_turn_done(void);
static void server_group_done(Group *group, Group *parent, bool committed);
#else
static bool server_claim(const char *normalized) {
    (void)normalized;
    return true;
}
static bool server_must_retry(void) {
    return false;
}
static void server_turn_done(void) {}
static void server_group_done(Group *group, Group *parent, bool committed) {
    (void)group;
    (void)parent;
    (void)committed;
}
#endif
// Programs that use the `mail` module are built with mail.c, where mail
// sent inside a group waits for the group to commit.
#ifdef DESTRIER_MAIL
static void mail_group_done(Group *group, Group *parent, bool committed);
#else
static void mail_group_done(Group *group, Group *parent, bool committed) {
    (void)group;
    (void)parent;
    (void)committed;
}
#endif
// Metrics changed inside a group count once it commits (observe.c).
#ifdef DESTRIER_OBSERVE
static void metric_group_done(Group *group, Group *parent, bool committed);
#else
static void metric_group_done(Group *group, Group *parent, bool committed) {
    (void)group;
    (void)parent;
    (void)committed;
}
#endif
// Programs that reach Redis are built with redis.c, where writes to Redis
// keys inside a group are held and sent when the outermost group commits.
#ifdef DESTRIER_REDIS
static bool redis_group_prepare(Group *group);
static bool redis_group_applied(void);
static void redis_group_done(Group *group, Group *parent, bool committed);
#else
static bool redis_group_prepare(Group *group) {
    (void)group;
    return false;
}
static bool redis_group_applied(void) {
    return false;
}
static void redis_group_done(Group *group, Group *parent, bool committed) {
    (void)group;
    (void)parent;
    (void)committed;
}
#endif
// What a file write gives when another request's claim on the file stands in
// the way: the group runs again.
#define CLAIM_CONFLICT "another request is writing this file; the handler runs again"
static char *normalized_path(const char *path);

// Temporary files not yet renamed or removed, removed at exit (a panic or a
// failure of the script leaves through `exit`).
static pthread_mutex_t temporaries_lock = PTHREAD_MUTEX_INITIALIZER;
static char **temporaries = NULL;
static size_t temporary_count = 0;
static size_t temporary_capacity = 0;
static _Atomic int64_t temporary_counter = 0;

static void remember_temporary(char *path) {
    pthread_mutex_lock(&temporaries_lock);
    if (temporary_count == temporary_capacity) {
        temporary_capacity = temporary_capacity == 0 ? 8 : temporary_capacity * 2;
        temporaries = realloc(temporaries, temporary_capacity * sizeof(char *));
        if (temporaries == NULL) {
            out_of_memory();
        }
    }
    temporaries[temporary_count++] = path;
    pthread_mutex_unlock(&temporaries_lock);
}

static void forget_temporary(const char *path) {
    pthread_mutex_lock(&temporaries_lock);
    for (size_t index = 0; index < temporary_count; index++) {
        if (temporaries[index] == path) {
            temporaries[index] = temporaries[--temporary_count];
            break;
        }
    }
    pthread_mutex_unlock(&temporaries_lock);
}

static void remove_temporaries(void) {
    pthread_mutex_lock(&temporaries_lock);
    for (size_t index = 0; index < temporary_count; index++) {
        unlink(temporaries[index]);
    }
    temporary_count = 0;
    pthread_mutex_unlock(&temporaries_lock);
}

#ifndef DESTRIER_WEB
// ----- Resources open in `with` blocks -----------------------------------------------
//
// The code of a `with` closes its resources when the block ends or is left.
// They are also kept in a list here, for the ways out that skip that code
// (spec item 306): a panic, `exit`, and a signal that stops the program
// (Ctrl-C, SIGTERM, a terminal that closes). Whoever takes a resource from
// the list closes it, once.
//
// A signal wakes a thread that waits for one from the first `with` on: it
// closes what is open, the last opened first, and lets the signal end the
// program as it would have. The other threads go on meanwhile, but one that
// comes to the end of a `with`, or of the program, waits there for the end.

typedef struct With {
    struct With *outer;  // opened before
    pthread_t thread;
    char *frame;  // about where the `with` is on its thread's stack
    void (*close)(void *value);
    bool closing;  // by the code of the `with` itself
    // The limit the block runs under: closing is not held to it.
    Limit *limit;
    _Alignas(16) char value[];
} With;

// How long the end of the program waits for the closes already running.
#define WITH_CLOSE_SECONDS 10

static void prepare_thread_stack(void);

static pthread_mutex_t with_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t with_changed = PTHREAD_COND_INITIALIZER;
static With *with_last = NULL;
static _Atomic bool with_leaving;
static bool with_watching = false;
// The thread that closes everything runs `close` functions, which may hold
// `with` blocks of their own.
static _Thread_local bool with_leaver;

static _Noreturn void with_wait_for_end(void) {
    for (;;) {
        sleep(1000);
    }
}

// Called with the lock.
static void with_unlink(With *entry) {
    With **place = &with_last;
    while (*place != entry) {
        place = &(*place)->outer;
    }
    *place = entry->outer;
}

// Closes a resource taken from the list. What was going on is over: its
// atomic group does not hold the effects of `close`, and a panic in it
// changes nothing.
static void with_run_close(With *entry) {
    Group *group = current_group;
    Limit *limit = current_limit;
    Boundary here;
    here.outer = boundary;
    here.stays = stays_here;
    current_group = NULL;
    current_limit = NULL;
    if (sigsetjmp(here.jump, 0) == 0) {
        boundary = &here;
        entry->close(entry->value);
    } else {
        free(panic_message);
        panic_message = NULL;
    }
    boundary = here.outer;
    current_group = group;
    current_limit = limit;
    free(entry);
}

// A panic leaves the frames of this thread below `above`: closes what their
// `with` blocks opened, before their values are gone.
static void with_abandon(char *above) {
    for (;;) {
        pthread_mutex_lock(&with_lock);
        With *entry = with_last;
        while (entry != NULL &&
               !(pthread_equal(entry->thread, pthread_self()) && entry->frame < above)) {
            entry = entry->outer;
        }
        if (entry == NULL) {
            pthread_mutex_unlock(&with_lock);
            return;
        }
        if (atomic_load(&with_leaving) && !with_leaver) {
            pthread_mutex_unlock(&with_lock);
            with_wait_for_end();
        }
        with_unlink(entry);
        pthread_mutex_unlock(&with_lock);
        if (entry->closing) {
            free(entry);
        } else {
            with_run_close(entry);
        }
    }
}

// The program ends: closes everything still open. A thread that comes here
// while another one does it waits for the end.
static void with_close_all(void) {
    if (with_leaver) {
        return;
    }
    if (atomic_exchange(&with_leaving, true)) {
        with_wait_for_end();
    }
    with_leaver = true;
    struct timespec limit;
    clock_gettime(CLOCK_REALTIME, &limit);
    limit.tv_sec += WITH_CLOSE_SECONDS;
    pthread_mutex_lock(&with_lock);
    for (;;) {
        With *entry = with_last;
        while (entry != NULL && entry->closing) {
            entry = entry->outer;
        }
        if (entry != NULL) {
            with_unlink(entry);
            pthread_mutex_unlock(&with_lock);
            with_run_close(entry);
            pthread_mutex_lock(&with_lock);
            continue;
        }
        // Closes that other threads are in the middle of.
        entry = with_last;
        while (entry != NULL && pthread_equal(entry->thread, pthread_self())) {
            entry = entry->outer;
        }
        if (entry == NULL || pthread_cond_timedwait(&with_changed, &with_lock, &limit) != 0) {
            break;
        }
    }
    pthread_mutex_unlock(&with_lock);
}

static void *with_leave(void *signalled) {
    (void)signalled;
    // This thread counts references while others may be counting them
    // without atomic steps: they stop doing so, and what they had begun is
    // done a moment later.
    destrier_sharing_forever();
    struct timespec moment = {0, 2000000};
    nanosleep(&moment, NULL);
    serial_thread = true;
    with_close_all();
    return NULL;
}

#ifdef DESTRIER_WINDOWS
static BOOL WINAPI with_console(DWORD event) {
    (void)event;
    static _Atomic bool once;
    if (!atomic_exchange(&once, true) && !atomic_load(&with_leaving)) {
        // Windows calls this on a small thread of its own.
        pthread_t thread;
        if (pthread_create(&thread, NULL, with_leave, NULL) == 0) {
            pthread_join(thread, NULL);
        }
        remove_temporaries();
    }
    return FALSE;  // and so the program ends
}

static void with_watch(void) {
    SetConsoleCtrlHandler(with_console, TRUE);
}
#else
static const int with_signals[] = {SIGINT, SIGTERM, SIGHUP};
#define WITH_SIGNALS (sizeof with_signals / sizeof with_signals[0])
static int with_pipe[2] = {-1, -1};

static void with_signal(int signal) {
    int problem = errno;
    // A second one ends the program at once.
    struct sigaction usual;
    memset(&usual, 0, sizeof usual);
    usual.sa_handler = SIG_DFL;
    for (size_t index = 0; index < WITH_SIGNALS; index++) {
        sigaction(with_signals[index], &usual, NULL);
    }
    unsigned char byte = (unsigned char)signal;
    ssize_t written = write(with_pipe[1], &byte, 1);
    (void)written;
    errno = problem;
}

static void *with_watch_main(void *argument) {
    (void)argument;
    sigset_t all;
    sigfillset(&all);
    sigdelset(&all, SIGSEGV);
    sigdelset(&all, SIGBUS);
    pthread_sigmask(SIG_BLOCK, &all, NULL);
    unsigned char signal = 0;
    while (read(with_pipe[0], &signal, 1) != 1) {
        if (errno != EINTR) {
            return NULL;
        }
    }
    prepare_thread_stack();
    with_leave(NULL);
    // Unless a thread is stuck writing: another may only be at it now.
    for (int tried = 0; tried < 100; tried++) {
        if (ftrylockfile(stdout) == 0) {
            fflush(stdout);
            funlockfile(stdout);
            break;
        }
        struct timespec moment = {0, 10000000};
        nanosleep(&moment, NULL);
    }
    remove_temporaries();
    kill(getpid(), signal);
    sleep(1);
    _exit(128 + signal);
}

// Called with the lock, by the first `with`. A signal the program ignores
// or handles already (a server, an app's window) is left alone.
static void with_watch(void) {
    if (pipe(with_pipe) != 0) {
        return;
    }
    fcntl(with_pipe[0], F_SETFD, FD_CLOEXEC);
    fcntl(with_pipe[1], F_SETFD, FD_CLOEXEC);
    pthread_attr_t attributes;
    pthread_attr_init(&attributes);
    pthread_attr_setdetachstate(&attributes, PTHREAD_CREATE_DETACHED);
    pthread_attr_setstacksize(&attributes, (size_t)8 * 1024 * 1024);
    pthread_t thread;
    int failed = pthread_create(&thread, &attributes, with_watch_main, NULL);
    pthread_attr_destroy(&attributes);
    if (failed != 0) {
        return;
    }
    for (size_t index = 0; index < WITH_SIGNALS; index++) {
        struct sigaction action;
        // Not its flags: macOS keeps SA_SIGINFO from the program that started
        // this one, when that one handled the signal.
        if (sigaction(with_signals[index], NULL, &action) == 0 &&
            action.sa_handler == SIG_DFL) {
            memset(&action, 0, sizeof action);
            action.sa_handler = with_signal;
            action.sa_flags = SA_RESTART;
            sigemptyset(&action.sa_mask);
            sigaction(with_signals[index], &action, NULL);
        }
    }
}
#endif

// A `with` opened a resource: `close` closes the value of `size` bytes at
// `value`, which the block holds until it is closed.
void *destrier_with_open(void (*close)(void *), const void *value, int64_t size) {
    With *entry = allocate_bytes(sizeof(With) + (size_t)size);
    entry->thread = pthread_self();
    entry->frame = (char *)__builtin_frame_address(0);
    entry->close = close;
    entry->closing = false;
    memcpy(entry->value, value, (size_t)size);
    pthread_mutex_lock(&with_lock);
    if (!with_watching) {
        with_watching = true;
        with_watch();
    }
    entry->outer = with_last;
    with_last = entry;
    pthread_mutex_unlock(&with_lock);
    return entry;
}

// The `with` is about to close the resource itself.
void destrier_with_closing(void *opened) {
    With *entry = opened;
    pthread_mutex_lock(&with_lock);
    bool taken = atomic_load(&with_leaving) && !with_leaver;
    if (!taken) {
        entry->closing = true;
        entry->limit = current_limit;
        current_limit = NULL;
    }
    pthread_mutex_unlock(&with_lock);
    if (taken) {
        with_wait_for_end();
    }
}

void destrier_with_closed(void *opened) {
    With *entry = opened;
    current_limit = entry->limit;
    pthread_mutex_lock(&with_lock);
    with_unlink(entry);
    pthread_cond_broadcast(&with_changed);
    pthread_mutex_unlock(&with_lock);
    free(entry);
}
#endif

static Staged *find_staged(Group *group, const char *normalized) {
    for (; group != NULL; group = group->parent) {
        for (Staged *staged = group->files; staged != NULL; staged = staged->next) {
            if (strcmp(staged->normalized, normalized) == 0) {
                return staged;
            }
        }
    }
    return NULL;
}

static void free_staged(Staged *staged) {
    free(staged->target);
    free(staged->normalized);
    free(staged->temporary);
    free(staged);
}

static void append_staged(Group *group, Staged *staged) {
    staged->next = NULL;
    Staged **slot = &group->files;
    while (*slot != NULL) {
        slot = &(*slot)->next;
    }
    *slot = staged;
}

static void hold_text(Group *group, const char *bytes, size_t length) {
    if (group->printed_length + length > group->printed_capacity) {
        size_t capacity = group->printed_capacity == 0 ? 256 : group->printed_capacity;
        while (capacity < group->printed_length + length) {
            capacity *= 2;
        }
        group->printed = realloc(group->printed, capacity);
        if (group->printed == NULL) {
            out_of_memory();
        }
        group->printed_capacity = capacity;
    }
    memcpy(group->printed + group->printed_length, bytes, length);
    group->printed_length += length;
}

// Holds a printed line: a byte for the stream ('o' for `print`, 'e' for
// `eprint`), its length, then the text and its line break, so that the
// group writes both streams in the order they were printed.
static void hold_line(Group *group, char stream, const String *string) {
    size_t length = (size_t)string->length + 1;
    hold_text(group, &stream, 1);
    hold_text(group, (const char *)&length, sizeof length);
    hold_text(group, string->bytes, (size_t)string->length);
    hold_text(group, "\n", 1);
}

// Writes out the lines `hold_line` held.
static void write_held(const char *held, size_t held_length) {
    size_t at = 0;
    while (at < held_length) {
        char stream = held[at];
        size_t length;
        memcpy(&length, held + at + 1, sizeof length);
        at += 1 + sizeof length;
        if (stream == 'e') {
            fflush(stdout);
            fwrite(held + at, 1, length, stderr);
        } else {
            fwrite(held + at, 1, length, stdout);
        }
        at += length;
    }
}

void destrier_atomic_begin(const String *writes) {
    if (current_group == NULL) {
        atomic_conflict = false;
    }
    Group *group = allocate_bytes(sizeof(Group));
    memset(group, 0, sizeof(Group));
    group->writes = writes;
    group->parent = current_group;
    current_group = group;
    if (group->parent == NULL) {
        store_group_begin(group);
    }
}

static void add_deleted_folder(Group *group, char *folder) {
    group->deleted_folders =
        realloc(group->deleted_folders, (group->deleted_folder_count + 1) * sizeof(char *));
    if (group->deleted_folders == NULL) {
        abort();
    }
    group->deleted_folders[group->deleted_folder_count++] = folder;
}

// Deletes a folder and everything inside it (links are removed, not
// followed); 0 on success, else errno is set.
static int remove_tree(const char *path) {
    struct stat information;
    if (lstat(path, &information) != 0) {
        return -1;
    }
    if (S_ISDIR(information.st_mode)) {
        DIR *folder = opendir(path);
        if (folder == NULL) {
            return -1;
        }
        struct dirent *entry;
        while ((entry = readdir(folder)) != NULL) {
            if (strcmp(entry->d_name, ".") == 0 || strcmp(entry->d_name, "..") == 0) {
                continue;
            }
            size_t length = strlen(path) + strlen(entry->d_name) + 2;
            char *inner = allocate_bytes(length);
            snprintf(inner, length, "%s/%s", path, entry->d_name);
            int result = remove_tree(inner);
            free(inner);
            if (result != 0) {
                int error = errno;
                closedir(folder);
                errno = error;
                return -1;
            }
        }
        closedir(folder);
        return rmdir(path);
    }
    return unlink(path);
}

static void add_folder(Group *group, char *folder) {
    group->folders = realloc(group->folders, (group->folder_count + 1) * sizeof(char *));
    if (group->folders == NULL) {
        out_of_memory();
    }
    group->folders[group->folder_count++] = folder;
}

static void atomic_put_in_place(Group *group);
void destrier_atomic_abort(void);

// Before a try again: a random pause, longer after each try (1 to 2, 4, 8,
// 16 ms), so that transactions that keep conflicting stop meeting.
static void atomic_pause(int64_t tries) {
    static _Thread_local unsigned int seed = 0;
    if (seed == 0) {
        seed = (unsigned int)time(NULL) ^ (unsigned int)(uintptr_t)&seed;
    }
    long most = 1000L << (tries < 4 ? tries : 4);
    struct timespec pause = {0, (most / 2 + rand_r(&seed) % most) * 1000L};
    nanosleep(&pause, NULL);
}

void destrier_atomic_commit(void) {
    Group *group = current_group;
    // The database commits first: a file put in place cannot be taken back.
    redis_group_prepare(group);
    sql_group_commit(group);
    atomic_put_in_place(group);
}

// Ends the group of an atomic block that finished, with a value
// (`succeeded`) or a failure. Gives 1 when the block must run again: its
// transaction conflicted with another, it is the thread's outermost group,
// and it has had fewer than ATOMIC_TRIES tries. The group is then undone.
int64_t destrier_atomic_end(int64_t succeeded, int64_t tries) {
    Group *group = current_group;
    bool outermost = group->parent == NULL;
    bool again_allowed = outermost && tries + 1 < ATOMIC_TRIES;
    if (!succeeded) {
        bool again = again_allowed && atomic_conflict;
        destrier_atomic_abort();
        if (again) {
            atomic_conflict = false;
            atomic_pause(tries);
            atomic_retrying = true;
        }
        return again;
    }
    // A request that arrived earlier needs a file this one claimed: it
    // gives way, before anything is committed.
    if (outermost && server_must_retry() && again_allowed) {
        destrier_atomic_abort();
        atomic_conflict = false;
        atomic_pause(tries);
        atomic_retrying = true;
        return 1;
    }
    // A write or a statement of the group met a conflict, and the group let
    // that failure go: what it did is not whole, so it runs again as well.
    if (outermost && atomic_conflict && again_allowed) {
        destrier_atomic_abort();
        atomic_conflict = false;
        atomic_pause(tries);
        atomic_retrying = true;
        return 1;
    }
    // Something the group read from a store changed since (or another
    // group runs alone): it runs again (see "Running alone").
    if (outermost && store_group_prepare(group)) {
        if (!again_allowed) {
            char message[128];
            snprintf(message, sizeof message,
                     "an atomic group's store writes conflicted with others %d times in a row",
                     ATOMIC_TRIES);
            raise_panic(copy_text(message));
        }
        destrier_atomic_abort();
        atomic_conflict = false;
        atomic_retrying = true;
        store_next_try = tries + 1 < STORE_TRIES ? STORES_AFTER : STORES_BY_ITSELF;
        return 1;
    }
    // A Redis key the group read changed since: it runs again. Redis has
    // no way to hold its writes until the database commits, so they go
    // first; once made they are not taken back.
    if (outermost && redis_group_prepare(group)) {
        // Other clients of the server are other programs, which nothing
        // here can make wait: a busy key gets more tries.
        if (tries + 1 >= REDIS_TRIES) {
            char message[128];
            snprintf(message, sizeof message,
                     "an atomic group's Redis keys were changed by others %d times in a row",
                     REDIS_TRIES);
            raise_panic(copy_text(message));
        }
        destrier_atomic_abort();
        atomic_conflict = false;
        atomic_pause(tries);
        atomic_retrying = true;
        return 1;
    }
    // A conflict at the commit: the transaction is rolled back already. Or
    // one the group let go on its last try: it must not pass for done.
    if ((sql_group_commit(group) || atomic_conflict) && outermost) {
        if (redis_group_applied()) {
            raise_panic(copy_text("an atomic group conflicted with another after its Redis "
                                  "writes were made"));
        }
        if (!again_allowed) {
            char message[128];
            snprintf(message, sizeof message,
                     "an atomic group conflicted with others %d times in a row",
                     ATOMIC_TRIES);
            raise_panic(copy_text(message));
        }
        destrier_atomic_abort();
        atomic_conflict = false;
        atomic_pause(tries);
        atomic_retrying = true;
        return 1;
    }
    atomic_put_in_place(group);
    return 0;
}

// Leaving a function early from inside `depth` atomic blocks: when the
// outermost of them is the thread's outermost group and its transaction
// conflicted, undoes them all and gives 1, so that it runs again.
int64_t destrier_atomic_retry(int64_t depth, int64_t tries) {
    Group *group = current_group;
    for (int64_t level = 1; level < depth && group != NULL; level++) {
        group = group->parent;
    }
    if (group == NULL || group->parent != NULL || !atomic_conflict ||
        tries + 1 >= ATOMIC_TRIES) {
        return 0;
    }
    for (int64_t level = 0; level < depth; level++) {
        destrier_atomic_abort();
    }
    atomic_conflict = false;
    atomic_pause(tries);
    atomic_retrying = true;
    return 1;
}

static void atomic_put_in_place(Group *group) {
    current_group = group->parent;
    if (group->parent == NULL) {
        atomic_retrying = false;
    }
    Group *parent = group->parent;
    Staged *staged = group->files;
    while (staged != NULL) {
        Staged *next = staged->next;
        if (parent != NULL) {
            Staged *existing = NULL;
            for (Staged *other = parent->files; other != NULL; other = other->next) {
                if (strcmp(other->normalized, staged->normalized) == 0) {
                    existing = other;
                }
            }
            if (existing != NULL) {
                if (staged->deleted) {
                    if (!existing->deleted) {
                        unlink(existing->temporary);
                        forget_temporary(existing->temporary);
                    }
                } else {
                    rename(staged->temporary, existing->temporary);
                    forget_temporary(staged->temporary);
                    if (existing->deleted) {
                        remember_temporary(existing->temporary);
                    }
                }
                existing->deleted = staged->deleted;
                free_staged(staged);
            } else {
                append_staged(parent, staged);
            }
        } else {
            if (staged->deleted) {
                if (unlink(staged->target) != 0 && errno != ENOENT) {
                    char message[512];
                    snprintf(message, sizeof message, "an atomic group could not delete %s: %s",
                             staged->target, strerror(errno));
                    raise_panic(copy_text(message));
                }
            } else if (rename(staged->temporary, staged->target) != 0) {
                char message[512];
                snprintf(message, sizeof message, "an atomic group could not put %s in place: %s",
                         staged->target, strerror(errno));
                raise_panic(copy_text(message));
            } else {
                forget_temporary(staged->temporary);
            }
            free_staged(staged);
        }
        staged = next;
    }
    for (size_t index = 0; index < group->folder_count; index++) {
        if (parent != NULL) {
            add_folder(parent, group->folders[index]);
        } else {
            free(group->folders[index]);
        }
    }
    free(group->folders);
    for (size_t index = 0; index < group->deleted_folder_count; index++) {
        if (parent != NULL) {
            add_deleted_folder(parent, group->deleted_folders[index]);
        } else {
            if (remove_tree(group->deleted_folders[index]) != 0 && errno != ENOENT) {
                char message[512];
                snprintf(message, sizeof message, "an atomic group could not delete %s: %s",
                         group->deleted_folders[index], strerror(errno));
                raise_panic(copy_text(message));
            }
            free(group->deleted_folders[index]);
        }
    }
    free(group->deleted_folders);
    if (parent != NULL) {
        hold_text(parent, group->printed, group->printed_length);
    } else if (group->printed_length > 0) {
        write_held(group->printed, group->printed_length);
    }
    log_pass_on(group);
    store_group_done(group, parent);
    server_group_done(group, parent, true);
    mail_group_done(group, parent, true);
    metric_group_done(group, parent, true);
    redis_group_done(group, parent, true);
    if (parent == NULL) {
        server_turn_done();
    }
    free(group->printed);
    free(group);
}

void destrier_atomic_abort(void) {
    Group *group = current_group;
    if (group->parent == NULL) {
        atomic_retrying = false;
    }
    sql_group_abort(group);
    store_group_abort(group);
    current_group = group->parent;
    server_group_done(group, group->parent, false);
    mail_group_done(group, group->parent, false);
    metric_group_done(group, group->parent, false);
    redis_group_done(group, group->parent, false);
    if (group->parent == NULL) {
        server_turn_done();
    }
    log_drop(group);
    Staged *staged = group->files;
    while (staged != NULL) {
        Staged *next = staged->next;
        if (!staged->deleted) {
            unlink(staged->temporary);
            forget_temporary(staged->temporary);
        }
        free_staged(staged);
        staged = next;
    }
    // Newest first, so that a folder created inside another goes first.
    for (size_t index = group->folder_count; index > 0; index--) {
        rmdir(group->folders[index - 1]);
        free(group->folders[index - 1]);
    }
    free(group->folders);
    for (size_t index = 0; index < group->deleted_folder_count; index++) {
        free(group->deleted_folders[index]);
    }
    free(group->deleted_folders);
    free(group->printed);
    free(group);
}

// Whether code runs inside an atomic group, where blocks stay on one thread.
static bool in_atomic_group(void) {
    return current_group != NULL;
}

void destrier_print(String *string) {
    if (current_group != NULL) {
        hold_line(current_group, 'o', string);
        return;
    }
    fwrite(string->bytes, 1, (size_t)string->length, stdout);
    fputc('\n', stdout);
}

// `eprint`: a line on the error output. What `print` wrote before it is
// written out first, so that a terminal shows both in the written order.
void destrier_eprint(String *string) {
    if (current_group != NULL) {
        hold_line(current_group, 'e', string);
        return;
    }
    fflush(stdout);
    fwrite(string->bytes, 1, (size_t)string->length, stderr);
    fputc('\n', stderr);
}

// `write_output`: text or bytes as they are, sent on at once, for what reads
// them at the other end.
void destrier_output_bytes(String *bytes) {
    if (current_group != NULL) {
        size_t length = (size_t)bytes->length;
        hold_text(current_group, "o", 1);
        hold_text(current_group, (const char *)&length, sizeof length);
        hold_text(current_group, bytes->bytes, length);
        return;
    }
    fwrite(bytes->bytes, 1, (size_t)bytes->length, stdout);
    fflush(stdout);
}
