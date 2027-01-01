// The pool of threads and what runs on it.
// Part of the runtime of every program: see runtime.c.

// ----- The thread pool -------------------------------------------------------
//
// The compiler turns a block whose statements can overlap into a *block*:
// one function per statement (a *node*) and the edges of the dependency
// graph between them, as a constant `BlockInfo`. `destrier_run_block` runs it
// and returns once every node has finished, so the statements' bindings,
// which live in the caller's stack frame, outlive every task that reads them.
//
// A node is queued only once every node it waits for has finished, so a
// worker never waits in the middle of a node. A thread that waits for a
// block to finish runs other queued nodes meanwhile. Each thread has its own
// queue: it takes its newest node first, and an idle thread steals the
// oldest node of another queue. A thread with nothing to do spins for a
// moment, then sleeps until a node is queued (one sleeper is woken per node)
// or the block it waits for finishes (its owner is woken).
//
// A node returns 0 when it finishes, or 1 when it leaves the function early
// (`?`, `return`, `fail`), having stored what the function returns in the
// frame. The earliest exit in source order wins: nodes written after it that
// have not started are skipped, nodes before it still run (spec item 43). A
// panic counts as an exit, and is raised again once the block is done.
//
// When the pool is busy (more queued nodes than threads), or a block's past
// runs held too little work to gain from the pool, the block runs its nodes
// one after the other on the calling thread instead, in source order, which
// respects every edge. This keeps deep recursion from flooding the queues
// with tiny tasks, and costs little more than plain calls.

typedef struct Block Block;
typedef int32_t (*NodeFunction)(void *frame, Block *block, int32_t node);

typedef struct Successor {
    int32_t node;  // the node that waits
    int32_t edge;  // the edge's index in the block
} Successor;

typedef struct NodeInfo {
    NodeFunction run;
    int32_t predecessors;  // how many edges the node waits for
    int32_t successor_count;
    const Successor *successors;
} NodeInfo;

// How much a block could gain from the pool, from its past runs: blocks
// with too little to gain run in order (see `should_run_in_parallel`). Written only
// when a run is measured, so that threads running the same block (a
// recursion) do not fight over its cache line.
struct BlockProfile {
    _Atomic int64_t runs;     // measured runs
    _Atomic int64_t average;  // nanoseconds `parallel_gain` gives, a moving average
    // For split statements (`destrier_split_wanted`): one more than the
    // shallowest stack depth (see `stack_depth`) at which a run gained too
    // little, or 0 while no run did.
    // For `map`, `filter` and `fold`: CROWDED when the calls were found to
    // slow each other down on several threads (see `run_chunks`).
    _Atomic int64_t depth_limit;
    // The order `run_in_order` runs the block's nodes in, worked out on its
    // first run in order (see `in_order_plan`), or NULL.
    _Atomic(int32_t *) order;
    // For blocks: how long a run takes from start to end on the pool and in
    // order, nanoseconds as moving averages, or 0 before the first (see
    // `slower_on_pool`).
    _Atomic int64_t pool_time;
    _Atomic int64_t order_time;
};

typedef struct BlockInfo {
    int32_t node_count;
    int32_t edge_count;
    const NodeInfo *nodes;
    BlockProfile *profile;
    // Nodes from this index on are helpers the compiler adds (comparing
    // paths, freeing a value after its last use), not statements. Run in
    // order, a helper runs as soon as what it waits for is done.
    int32_t statement_count;
} BlockInfo;

enum { NODE_DONE = 0, NODE_EXITED = 1, NODE_PANICKED = 2, NODE_SKIPPED = 3 };

struct Block {
    const BlockInfo *info;
    void *frame;
    bool parallel;
    int64_t depth;               // `stack_depth` where the block was run
    Limit *limit;                // the limit its nodes run under, or NULL
#ifdef DESTRIER_OBSERVE
    TraceContext *trace;  // the span they are in, or NULL
#endif
    int32_t owner;               // the thread waiting for the block
    _Atomic int32_t remaining;   // nodes not finished yet (see `finish_node`)
    _Atomic int32_t exit_index;  // the earliest node that left, or INT32_MAX
    _Atomic int64_t work;        // nanoseconds of work in the nodes
    int64_t *node_work;          // per node
    _Atomic int32_t *waiting;    // per node: edges not released yet
    _Atomic bool *released;      // per edge
    int8_t *status;              // per node, read once the block is done
    char **panic_messages;       // per node
};

typedef struct Task {
    Block *block;
    int32_t node;
} Task;

#define CACHE_LINE 64

// A thread's queue: a ring buffer behind a lock. `count` may be read
// without the lock, to skip empty queues when stealing.
typedef struct Queue {
    _Alignas(CACHE_LINE) pthread_mutex_t lock;
    Task *tasks;
    size_t head;
    _Atomic size_t count;
    size_t capacity;
} Queue;

// Where a thread sleeps. `sleeping` is set by the thread before it checks
// for work one last time, and cleared by whoever wakes it.
typedef struct Parker {
    _Alignas(CACHE_LINE) _Atomic int32_t sleeping;
    bool notified;
    pthread_mutex_t lock;
    pthread_cond_t condition;
} Parker;

static int thread_count = 1;
// The pool's queues and parkers: one per worker, the first for the script's
// thread, and one more for Apple's main thread (`pool_main_slot`),
// which runs the graphics module's window and its splits (issue #277). A
// thread with a slot of its own is woken alone: two threads that shared one
// parker took each other's wake-ups and slept for good.
static _Atomic int slot_count = 1;
// Past those, slots for threads that run the work of `within` and
// `first_of` (`destrier_first_finished`), looked at only once one is used.
#define MOST_GUESTS 32
static int first_guest = 1;
static Queue *queues;
static Parker *parkers;
static _Alignas(CACHE_LINE) _Atomic int64_t queued;
static _Alignas(CACHE_LINE) _Atomic int32_t sleepers;
static _Alignas(CACHE_LINE) _Atomic bool pool_ready;
static pthread_once_t pool_once = PTHREAD_ONCE_INIT;
// Counts blocks so that one run in 16 is measured: a per-thread count, so
// that it costs no shared write.
static _Thread_local uint32_t tick;
// What a block's work is measured with. A thread waiting for a block runs
// nodes of any block meanwhile, or sleeps: that time is not the waiting
// node's work, but the work of the block it waits for is. So a thread adds
// up the time it spends waiting for blocks (`waited`) and the work of those
// blocks (`awaited_work`), and a node's work is its time minus the first
// plus the second.
static _Thread_local int64_t waited;
static _Thread_local int64_t awaited_work;

// Statistics printed at the end when DESTRIER_STATS is set, used by tests to
// check that work really overlapped. Counted only then: they are shared
// counters, which would cost every node a contended write.
static bool statistics;
static _Atomic int64_t parallel_blocks;
static _Atomic int64_t sequential_blocks;
static _Atomic int64_t nodes_run;
// Threads running a node (not counting time asleep waiting for a block).
static _Atomic int32_t busy_threads;
static _Atomic int32_t peak_busy;
static _Thread_local int32_t node_depth;
static _Atomic int64_t edges_dropped;
// Pairs of items whose keys `destrier_list_map_keyed` compared.
static _Atomic int64_t item_pairs;

static void print_statistics(void) {
    if (getenv("DESTRIER_STATS") == NULL) {
        return;
    }
    fprintf(stderr,
            "stats: threads %d, parallel blocks %" PRId64 ", sequential blocks %" PRId64
            ", nodes %" PRId64 ", peak busy threads %d, edges dropped early %" PRId64
            ", peak objects %" PRId64 ", item pairs compared %" PRId64 "\n",
            thread_count, atomic_load(&parallel_blocks), atomic_load(&sequential_blocks),
            atomic_load(&nodes_run), (int)atomic_load(&peak_busy), atomic_load(&edges_dropped),
            atomic_load(&peak_objects), atomic_load(&item_pairs));
}

static void become_busy(void) {
    int32_t busy = atomic_fetch_add(&busy_threads, 1) + 1;
    int32_t peak = atomic_load(&peak_busy);
    while (busy > peak && !atomic_compare_exchange_weak(&peak_busy, &peak, busy)) {
    }
}

static inline void cpu_relax(void) {
#if defined(__x86_64__) || defined(__i386__)
    __builtin_ia32_pause();
#elif defined(__aarch64__)
    __asm__ __volatile__("yield");
#endif
}

static void notify(Parker *parker) {
    pthread_mutex_lock(&parker->lock);
    parker->notified = true;
    pthread_cond_signal(&parker->condition);
    pthread_mutex_unlock(&parker->lock);
}

// Wakes the given thread if it sleeps.
static void wake_thread(int index) {
    Parker *parker = &parkers[index];
    int32_t expected = 1;
    if (atomic_load(&parker->sleeping) == 1 &&
        atomic_compare_exchange_strong(&parker->sleeping, &expected, 0)) {
        notify(parker);
    }
}

// Wakes one sleeping thread, if any: a node was queued.
static void wake_one(void) {
    if (atomic_load(&sleepers) == 0) {
        return;
    }
    for (int offset = 1; offset <= slot_count; offset++) {
        Parker *parker = &parkers[(thread_index + offset) % slot_count];
        int32_t expected = 1;
        if (atomic_load(&parker->sleeping) == 1 &&
            atomic_compare_exchange_strong(&parker->sleeping, &expected, 0)) {
            notify(parker);
            return;
        }
    }
}

// Sleeps until woken, unless there is work or the awaited block is done.
// The sleeper sets its flag and counts itself before checking, and a waker
// changes what is checked before reading the count and the flag, so no
// wake-up is lost (all of these are sequentially consistent).
static void park(_Atomic int32_t *remaining) {
    Parker *parker = &parkers[thread_index];
    atomic_store(&parker->sleeping, 1);
    atomic_fetch_add(&sleepers, 1);
    if (atomic_load(&queued) > 0 || atomic_load(remaining) <= 0) {
        int32_t expected = 1;
        if (atomic_compare_exchange_strong(&parker->sleeping, &expected, 0)) {
            atomic_fetch_sub(&sleepers, 1);
            return;
        }
        // Someone is waking this thread already: take the notification.
    }
    if (statistics && node_depth > 0) {
        atomic_fetch_sub(&busy_threads, 1);
    }
    pthread_mutex_lock(&parker->lock);
    while (!parker->notified) {
        pthread_cond_wait(&parker->condition, &parker->lock);
    }
    parker->notified = false;
    pthread_mutex_unlock(&parker->lock);
    atomic_fetch_sub(&sleepers, 1);
    if (statistics && node_depth > 0) {
        become_busy();
    }
}

// Queues a node on this thread's queue. With `eager` false, no sleeping
// thread is woken for the first node of the queue: this thread takes that
// one itself right after (it calls this only when it goes back to its queue
// next), and a chain of nodes stays on one thread without a system call.
static void push_task(Block *block, int32_t node, bool eager) {
    sharing_resume();
    Queue *queue = &queues[thread_index];
    pthread_mutex_lock(&queue->lock);
    size_t count = atomic_load_explicit(&queue->count, memory_order_relaxed);
    if (count == queue->capacity) {
        size_t capacity = queue->capacity == 0 ? 64 : queue->capacity * 2;
        Task *tasks = allocate_bytes(capacity * sizeof(Task));
        for (size_t index = 0; index < count; index++) {
            tasks[index] = queue->tasks[(queue->head + index) % queue->capacity];
        }
        free(queue->tasks);
        queue->tasks = tasks;
        queue->head = 0;
        queue->capacity = capacity;
    }
    queue->tasks[(queue->head + count) % queue->capacity] = (Task){block, node};
    atomic_store_explicit(&queue->count, count + 1, memory_order_relaxed);
    pthread_mutex_unlock(&queue->lock);
    atomic_fetch_add(&queued, 1);
    if (eager || count > 0) {
        wake_one();
    }
}

// The newest task of this thread's queue, or else the oldest of another's.
// Tasks of blocks shallower than `least` (see `stack_depth`) are left
// alone; INT64_MIN takes any. `idle`: the thread is not counted in
// `running_threads`, and is once it has a task.
static bool find_task(Task *out, int64_t least, bool idle) {
    for (int offset = 0; offset < slot_count; offset++) {
        int index = (thread_index + offset) % slot_count;
        Queue *queue = &queues[index];
        if (atomic_load_explicit(&queue->count, memory_order_relaxed) == 0) {
            continue;
        }
        pthread_mutex_lock(&queue->lock);
        size_t count = atomic_load_explicit(&queue->count, memory_order_relaxed);
        bool found = count > 0;
        if (found) {
            size_t position = offset == 0 ? (queue->head + count - 1) % queue->capacity : queue->head;
            if (queue->tasks[position].block->depth < least) {
                found = false;
            } else {
                *out = queue->tasks[position];
                if (offset != 0) {
                    queue->head = (queue->head + 1) % queue->capacity;
                }
                atomic_store_explicit(&queue->count, count - 1, memory_order_relaxed);
            }
        }
        pthread_mutex_unlock(&queue->lock);
        if (found) {
            if (idle) {
                atomic_fetch_add(&running_threads, 1);
            }
            atomic_fetch_sub(&queued, 1);
            return true;
        }
    }
    return false;
}

// Returns false when the edge was already released. `eager` as for
// `push_task`.
static bool release_edge(Block *block, Successor successor, bool eager) {
    if (atomic_exchange(&block->released[successor.edge], true)) {
        return false;
    }
    if (atomic_fetch_sub(&block->waiting[successor.node], 1) == 1) {
        push_task(block, successor.node, eager);
    }
    return true;
}

static int64_t now(void) {
    struct timespec time;
    clock_gettime(CLOCK_MONOTONIC, &time);
    return (int64_t)time.tv_sec * 1000000000 + time.tv_nsec;
}

// Runs a node of a block on the pool.
// How deep a thread is in the work it does, in bytes of stack, counting
// the depth of the block that handed it its current node: a node of a
// recursion stolen by another thread is as deep there as where it was
// split. In a recursion, the deeper a call, the less work it does, which
// is what split statements need to know (see `destrier_split_wanted`).
static _Thread_local char *stack_base;

static inline int64_t stack_depth(void) {
    char *here = __builtin_frame_address(0);
    if (stack_base == NULL) {
        stack_base = here;
    }
    return stack_base - here;
}

// The stack address at which this thread last found a split statement too
// deep to split: functions with split statements called below it (with a
// lower frame address) skip asking, and run as written. A node run by the
// pool starts with none.
_Thread_local char *destrier_split_floor;
#ifdef DESTRIER_WINDOWS
// Generated code reaches the floor through this on Windows: MinGW's GCC
// emulates thread-local variables, which LLVM's code cannot read directly.
char **destrier_split_floor_place(void) {
    return &destrier_split_floor;
}
#endif

// Counts a node as finished. The last one of a block whose owner is another
// thread lets that thread go on: it is counted as running first, which
// `remaining` tells it by going to BLOCK_HANDED instead of zero.
#define BLOCK_HANDED (-1)

static void finish_node(Block *block) {
    // Read before the count: once no node is left, the owner may return and
    // the block, which lives in the owner's stack frame, is gone.
    int owner = block->owner;
    int32_t left = atomic_load(&block->remaining);
    for (;;) {
        if (left == 1) {
            // Only this node is left, so nobody else changes the count.
            if (owner == thread_index) {
                atomic_store(&block->remaining, 0);
                return;
            }
            sharing_resume();
            atomic_fetch_add(&running_threads, 1);
            atomic_store(&block->remaining, BLOCK_HANDED);
            wake_thread(owner);
            return;
        }
        if (atomic_compare_exchange_weak(&block->remaining, &left, left - 1)) {
            return;
        }
    }
}

// The function leaves through this node, unless one written earlier does.
static void leave_node(Block *block, int32_t node) {
    int32_t earliest = atomic_load(&block->exit_index);
    while (node < earliest &&
           !atomic_compare_exchange_weak(&block->exit_index, &earliest, node)) {
    }
}

static void run_node(Block *block, int32_t node) {
    int8_t status;
    if (atomic_load(&block->exit_index) < node) {
        // Written after an exit that already happened: cancelled.
        status = NODE_SKIPPED;
    } else if (block->limit != NULL && limit_over(block->limit)) {
        // Nobody waits for it any more.
        status = NODE_PANICKED;
        block->panic_messages[node] = copy_text(LIMIT_MARK);
        leave_node(block, node);
    } else {
        Limit *outer_limit = current_limit;
        current_limit = block->limit;
#ifdef DESTRIER_OBSERVE
        TraceContext *outer_trace = trace_current;
        trace_current = block->trace;
#endif
        if (node_depth++ == 0 && statistics) {
            become_busy();
        }
        if (statistics) {
            atomic_fetch_add(&nodes_run, 1);
        }
        int64_t started = now();
        int64_t outer_waited = waited;
        int64_t outer_awaited = awaited_work;
        waited = 0;
        awaited_work = 0;
        Boundary here;
        here.outer = boundary;
        here.stays = stays_here;
        char *outer_base = stack_base;
        char *outer_floor = destrier_split_floor;
        destrier_split_floor = NULL;
        stack_base = (char *)__builtin_frame_address(0) + block->depth;
        if (sigsetjmp(here.jump, 0) == 0) {
            boundary = &here;
            int32_t result = block->info->nodes[node].run(block->frame, block, node);
            status = result == 0 ? NODE_DONE : NODE_EXITED;
        } else {
            status = NODE_PANICKED;
            block->panic_messages[node] = panic_message;
            panic_message = NULL;
        }
        boundary = here.outer;
        stack_base = outer_base;
        destrier_split_floor = outer_floor;
        int64_t work = now() - started - waited + awaited_work;
        waited = outer_waited;
        awaited_work = outer_awaited;
        block->node_work[node] = work;
        atomic_fetch_add_explicit(&block->work, work, memory_order_relaxed);
        if (--node_depth == 0 && statistics) {
            atomic_fetch_sub(&busy_threads, 1);
        }
        current_limit = outer_limit;
#ifdef DESTRIER_OBSERVE
        trace_current = outer_trace;
#endif
        if (status != NODE_DONE) {
            leave_node(block, node);
        }
    }
    block->status[node] = status;
    const NodeInfo *info = &block->info->nodes[node];
    for (int32_t index = 0; index < info->successor_count; index++) {
        release_edge(block, info->successors[index], false);
    }
    finish_node(block);
}

// About how many times a thread with nothing to do checks again before it
// sleeps: waking a sleeping thread costs a system call on both sides, far
// more than most nodes.
#define SPINS 4000

// How many threads have nothing to do (they spin or sleep in
// `help_until_done`). Read by the code of split statements before anything
// else, so that when every thread is busy a split statement costs one load:
// see `destrier_split_wanted`. Starts at 1 so that the first split statement
// starts the pool, which sets the real count.
_Alignas(CACHE_LINE) _Atomic int32_t destrier_idle_threads = 1;

// Runs queued nodes until `remaining` reaches zero. `idle`: the thread is
// counted in `destrier_idle_threads` already (a new worker). `least`: only
// nodes of blocks at least this deep run meanwhile (see `run_on_pool`).
static void help_until_done(_Atomic int32_t *remaining, bool idle, int64_t least) {
    for (;;) {
        if (atomic_load(remaining) <= 0) {
            break;
        }
        Task task;
        if (find_task(&task, least, idle)) {
            if (idle) {
                atomic_fetch_sub_explicit(&destrier_idle_threads, 1, memory_order_relaxed);
                idle = false;
            }
            run_node(task.block, task.node);
            continue;
        }
        if (!idle) {
            atomic_fetch_add_explicit(&destrier_idle_threads, 1, memory_order_relaxed);
            atomic_fetch_sub(&running_threads, 1);
            idle = true;
        }
        for (int spin = 0; spin < SPINS; spin++) {
            cpu_relax();
            if ((least == INT64_MIN && atomic_load_explicit(&queued, memory_order_relaxed) > 0) ||
                atomic_load_explicit(remaining, memory_order_relaxed) <= 0) {
                break;
            }
        }
        if (atomic_load(remaining) <= 0) {
            break;
        }
        if (find_task(&task, least, idle)) {
            atomic_fetch_sub_explicit(&destrier_idle_threads, 1, memory_order_relaxed);
            idle = false;
            run_node(task.block, task.node);
            continue;
        }
        if (least != INT64_MIN && atomic_load(&queued) > 0) {
            // Queued nodes this thread leaves alone: no sleeping, since
            // nothing would wake it.
            continue;
        }
        park(remaining);
    }
    // An idle thread goes on only once another finished its block, and
    // counted it as running; one still running then is counted twice.
    if (idle) {
        atomic_fetch_sub_explicit(&destrier_idle_threads, 1, memory_order_relaxed);
    } else if (atomic_load(remaining) == BLOCK_HANDED) {
        atomic_fetch_sub(&running_threads, 1);
    }
}

// Asked now and then by a thread running Destrier code: whether it is the
// only one, to count without atomic steps (see `running_threads`).
static inline void sharing_check(void) {
    if (atomic_load_explicit(&destrier_sharing, memory_order_relaxed) != 0 && !serial_thread &&
        !atomic_load_explicit(&sharing_always, memory_order_relaxed) &&
        atomic_load(&queued) == 0 && atomic_load(&running_threads) == 1) {
        atomic_store(&destrier_sharing, 0);
    }
}

static void prepare_thread_stack(void);

static void *worker_main(void *argument) {
    thread_index = (int)(intptr_t)argument;
    prepare_thread_stack();
    _Atomic int32_t never = 1;
    help_until_done(&never, true, INT64_MIN);
    return NULL;
}

#if defined(__linux__) && !defined(__ANDROID__)
#include <sched.h>
// The processors a cgroup's CPU limit (cgroup v2 `cpu.max`, v1
// `cpu.cfs_quota_us` / `cpu.cfs_period_us`) lets the program use, rounded
// up, or 0 when there is no limit.
static long cgroup_processors(void) {
    long long quota = -1, period = 0;
    FILE *file = fopen("/sys/fs/cgroup/cpu.max", "r");
    if (file != NULL) {
        char first[32] = {0};
        if (fscanf(file, "%31s %lld", first, &period) == 2 && strcmp(first, "max") != 0) {
            quota = strtoll(first, NULL, 10);
        }
        fclose(file);
    } else {
        file = fopen("/sys/fs/cgroup/cpu/cpu.cfs_quota_us", "r");
        if (file != NULL) {
            if (fscanf(file, "%lld", &quota) != 1) {
                quota = -1;
            }
            fclose(file);
        }
        file = fopen("/sys/fs/cgroup/cpu/cpu.cfs_period_us", "r");
        if (file != NULL) {
            if (fscanf(file, "%lld", &period) != 1) {
                period = 0;
            }
            fclose(file);
        }
    }
    if (quota <= 0 || period <= 0) {
        return 0;
    }
    return (long)((quota + period - 1) / period);
}
#endif

// How many threads the pool gets when DESTRIER_THREADS does not say: the
// processors this program may run on. A container sees every processor of
// its host in `sysconf`; the ones it may use (its affinity) and its CPU
// limit can be far fewer, and each thread keeps memory of its own (its
// allocator's pages), so threads past those cost memory for nothing.
static long usable_processors(void) {
    long count = sysconf(_SC_NPROCESSORS_ONLN);
#if defined(__linux__) && !defined(__ANDROID__)
    cpu_set_t set;
    if (sched_getaffinity(0, sizeof set, &set) == 0) {
        long allowed = CPU_COUNT(&set);
        if (allowed > 0 && (count <= 0 || allowed < count)) {
            count = allowed;
        }
    }
    long limit = cgroup_processors();
    if (limit > 0 && (count <= 0 || limit < count)) {
        count = limit;
    }
#endif
    return count;
}

static void start_pool(void) {
    statistics = getenv("DESTRIER_STATS") != NULL;
    long count = 0;
    const char *wanted = getenv("DESTRIER_THREADS");
    if (wanted != NULL) {
        count = strtol(wanted, NULL, 10);
    }
    if (count <= 0) {
        count = usable_processors();
    }
    if (count <= 0) {
        count = 1;
    }
    // One slot is kept for the main thread.
    if (count > MAXIMUM_THREADS - 1 - MOST_GUESTS) {
        count = MAXIMUM_THREADS - 1 - MOST_GUESTS;
    }
    long slots = count + 1 + MOST_GUESTS;
    queues = aligned_alloc(CACHE_LINE, (size_t)slots * sizeof(Queue));
    parkers = aligned_alloc(CACHE_LINE, (size_t)slots * sizeof(Parker));
    if (queues == NULL || parkers == NULL) {
        out_of_memory();
    }
    memset(queues, 0, (size_t)slots * sizeof(Queue));
    memset(parkers, 0, (size_t)slots * sizeof(Parker));
    for (long index = 0; index < slots; index++) {
        pthread_mutex_init(&queues[index].lock, NULL);
        pthread_mutex_init(&parkers[index].lock, NULL);
        pthread_cond_init(&parkers[index].condition, NULL);
    }
    thread_count = (int)count;
    slot_count = (int)count + 1;
    first_guest = (int)count + 1;
    // Every worker starts idle (and counted).
    atomic_store(&destrier_idle_threads, (int32_t)count - 1);
    pthread_attr_t attributes;
    pthread_attr_init(&attributes);
    pthread_attr_setdetachstate(&attributes, PTHREAD_CREATE_DETACHED);
    // Deep recursion runs on workers too.
    pthread_attr_setstacksize(&attributes, (size_t)256 * 1024 * 1024);
    for (long index = 1; index < count; index++) {
        pthread_t thread;
        if (pthread_create(&thread, &attributes, worker_main, (void *)(intptr_t)index) != 0) {
            // Fewer threads than asked for: the pool works with what it has.
            thread_count = (int)index;
            atomic_fetch_sub(&destrier_idle_threads, (int32_t)(count - index));
            break;
        }
    }
    pthread_attr_destroy(&attributes);
    atomic_store_explicit(&pool_ready, true, memory_order_release);
}

static inline void ensure_pool(void) {
    if (!atomic_load_explicit(&pool_ready, memory_order_acquire)) {
        pthread_once(&pool_once, start_pool);
    }
}

#if defined(__APPLE__) && !defined(DESTRIER_WEB)
// Gives the calling thread (Apple's main thread, which runs the jobs the
// script hands it) the pool's last slot, apart from the script's thread,
// whose slot it shared before.
static void pool_main_slot(void) {
    ensure_pool();
    thread_index = first_guest - 1;
}
#endif

// Below this many nanoseconds of work that could overlap, handing nodes to
// other threads costs more than it gains.
#define WORTH_SPLITTING 20000

// The profile of the block `destrier_split_wanted` said yes to, which runs
// right after: its own average does not count then.
static _Thread_local BlockProfile *split_approved;
// Set with it, for `run_on_pool`.
static _Thread_local bool running_split;

// A block runs on the pool when the pool has room and the block's past runs
// held enough work that could overlap. Its first runs always use the pool, and now and then
// (one block in 1024 per thread) one that came close to the line is tried
// again while threads are idle, so a block whose work grew (or whose first
// calls were the short ones of a recursion) gets another chance. A block far
// below the line is not: waking a thread for it costs more than its whole
// run (in a JSON parse, 400 such tries of blocks gaining 1 us each cost 30
// ms on 4 threads), and its timed runs in order (`run_in_order`, one in 256)
// already move its average when its work grows.
#define WORTH_TRYING_AGAIN (WORTH_SPLITTING / 4)

// The work of a node on the pool is measured with what the pool adds to it:
// locks, waking threads, waiting for a processor. For a small block that is
// more than the block's own work, and it looked worth the pool because it
// ran there (an app's layout took five times as long on 4 threads as on
// one). So a block that gains less than this runs in order one time in 16,
// and what it could gain is learned from those runs.
#define WORTH_CHECKING (100 * WORTH_SPLITTING)
static _Thread_local bool check_in_order;

// The work of a block says what it could gain, not what it does gain: once
// several threads run, references are counted with atomic operations and the
// objects its nodes share move from one processor's cache to the other's.
// The frames of an app with widgets took a quarter longer on four threads
// than on one for that. So the blocks that are checked are also timed from
// start to end both ways, and one that takes longer on the pool runs in
// order, but for one run in 64, which tries again.
static bool slower_on_pool(const BlockProfile *profile) {
    int64_t order = atomic_load_explicit(&profile->order_time, memory_order_relaxed);
    return order != 0 && atomic_load_explicit(&profile->pool_time, memory_order_relaxed) > order;
}

static void record_time(_Atomic int64_t *kept, int64_t time) {
    int64_t average = atomic_load_explicit(kept, memory_order_relaxed);
    int64_t next = average == 0 ? time : average + (time - average) / 8;
    int64_t step = next > average ? next - average : average - next;
    // Small moves are not written: see `record_average`.
    if (step * 32 > average) {
        atomic_store_explicit(kept, next, memory_order_relaxed);
    }
}

static bool should_run_in_parallel(const BlockInfo *info) {
    if (thread_count <= 1 || serial_thread || stays_here > 0 ||
        atomic_load_explicit(&queued, memory_order_relaxed) >= thread_count ||
        in_atomic_group()) {
        return false;
    }
    if (split_approved != NULL && split_approved == info->profile) {
        // `destrier_split_wanted` just said yes for this block.
        split_approved = NULL;
        running_split = true;
        return true;
    }
    if (atomic_load_explicit(&info->profile->runs, memory_order_relaxed) < 4) {
        return true;
    }
    int64_t average = atomic_load_explicit(&info->profile->average, memory_order_relaxed);
    if (average >= WORTH_SPLITTING) {
        if (average < WORTH_CHECKING) {
            if ((tick & 15) == 0 ||
                atomic_load_explicit(&info->profile->order_time, memory_order_relaxed) == 0) {
                check_in_order = true;
                return false;
            }
            return !slower_on_pool(info->profile) || (tick & 63) == 1;
        }
        return true;
    }
    return (tick & 1023) == 0 && average >= WORTH_TRYING_AGAIN &&
           atomic_load_explicit(&sleepers, memory_order_relaxed) > 0;
}

static int64_t stack_depth(void);

// Whether the parts of a split statement should run as a block now, rather
// than the statement as written (the compiler turns `f(a) + f(b)` into both
// and asks this first; see src/codegen/split.rs). Only when some thread is
// idle with no queued node waiting for it, and the block's past runs say
// that, this deep, its parts are worth the pool: in a recursion, the calls
// near the top split while threads are free, and the rest run as plain
// calls, which LLVM optimizes as usual. One block in 1024 tries anyway, in
// case calls this deep got bigger.
int32_t destrier_split_wanted(BlockProfile *profile) {
    if (serial_thread) {
        // Never, on this thread: no call on it asks again.
        destrier_split_floor = (char *)UINTPTR_MAX;
        return 0;
    }
    ensure_pool();
    if (thread_count <= 1 || stays_here > 0 || in_atomic_group()) {
        return 0;
    }
    if (atomic_load_explicit(&destrier_idle_threads, memory_order_relaxed) <=
        atomic_load_explicit(&queued, memory_order_relaxed)) {
        return 0;
    }
    int64_t limit = atomic_load_explicit(&profile->depth_limit, memory_order_relaxed);
    if (limit == 0 || stack_depth() < limit - 1 || (++tick & 1023) == 0) {
        split_approved = profile;
        destrier_split_floor = NULL;
        return 1;
    }
    // The calls this one makes are deeper still: they go straight to their
    // plain copy (see `destrier_split_floor`).
    destrier_split_floor = __builtin_frame_address(0);
    return 0;
}

// Learns how deep a split statement's block stops being worth the pool: a
// run that gained too little makes that depth the limit, a run that gained
// enough at or below the limit moves it past.
static void record_depth(BlockProfile *profile, int64_t depth, int64_t gain) {
    int64_t limit = atomic_load_explicit(&profile->depth_limit, memory_order_relaxed);
    if (gain < WORTH_SPLITTING) {
        if (limit == 0 || depth < limit - 1) {
            atomic_store_explicit(&profile->depth_limit, depth + 1, memory_order_relaxed);
        }
    } else if (limit != 0 && depth >= limit - 1) {
        atomic_store_explicit(&profile->depth_limit, depth + 2, memory_order_relaxed);
    }
}

// Every thread running a block (or a `map` over a pure function) reads its
// profile, so a write to it costs each of them a cache miss: a recursion
// whose calls all run one block made this line bounce between cores on
// every call. So a profile is written only when that changes what is
// decided from it: its first runs are counted, and its average moves only by
// steps of more than a sixteenth of it and of `least` (small moves of a hint
// change nothing), or when it crosses `line`.
static void record_average(BlockProfile *profile, int64_t value, int64_t least, int64_t line) {
    int64_t runs = atomic_load_explicit(&profile->runs, memory_order_relaxed);
    int64_t average = atomic_load_explicit(&profile->average, memory_order_relaxed);
    // Races between threads only blur the average, which is a hint.
    int64_t next = runs == 0 ? value : average + (value - average) / 8;
    int64_t step = next > average ? next - average : average - next;
    int64_t size = average < 0 ? -average : average;
    if (runs == 0 || (step * 16 > size && step * 16 > least) ||
        (next >= line) != (average >= line)) {
        atomic_store_explicit(&profile->average, next, memory_order_relaxed);
    }
    if (runs < 4) {
        atomic_store_explicit(&profile->runs, runs + 1, memory_order_relaxed);
    }
}

static void record_run(BlockProfile *profile, int64_t gain) {
    record_average(profile, gain, WORTH_SPLITTING, WORTH_SPLITTING);
}

// The most a run of a block could have gained from the pool, given the work
// of each node: all of it, less the longest chain of nodes that wait for
// each other. A block whose nodes form one chain gains nothing, however
// long. `scratch` holds a number per node.
static int64_t parallel_gain(const BlockInfo *info, const int64_t *work, int64_t *scratch) {
    int32_t count = info->node_count;
    int64_t total = 0;
    int64_t longest = 0;
    for (int32_t node = 0; node < count; node++) {
        scratch[node] = 0;  // when the node could start at the earliest
    }
    for (int32_t node = 0; node < count; node++) {
        int64_t finish = scratch[node] + work[node];
        total += work[node];
        if (finish > longest) {
            longest = finish;
        }
        const NodeInfo *node_info = &info->nodes[node];
        for (int32_t index = 0; index < node_info->successor_count; index++) {
            int32_t successor = node_info->successors[index].node;
            if (successor <= node) {
                // Not in order (the compiler numbers nodes in order): say
                // the block could gain all of its work.
                return total;
            }
            if (scratch[successor] < finish) {
                scratch[successor] = finish;
            }
        }
    }
    return total - longest;
}

static int32_t run_on_pool(const BlockInfo *info, void *frame);
static int32_t run_in_order(const BlockInfo *info, void *frame);

int32_t destrier_run_block(const BlockInfo *info, void *frame) {
    ensure_pool();
    sharing_check();
    tick++;
    if (should_run_in_parallel(info)) {
        return run_on_pool(info, frame);
    }
    return run_in_order(info, frame);
}

// The order a block's nodes run in on one thread: each statement in source
// order, each followed by the helpers that it was the last thing they waited
// for (and the helpers waiting for those in turn), then the helpers that
// wait for no statement. The edges are the same on every run, so this is
// worked out once per block and kept in its profile; running in order is
// then a loop over the plan. The plan is its length, then that many nodes.
static int32_t *plan_in_order(const BlockInfo *info) {
    int32_t count = info->node_count;
    int32_t statements = info->statement_count;
    int32_t helper_count = count - statements;
    int32_t *waiting = allocate_bytes((size_t)helper_count * sizeof(int32_t) + 1);
    for (int32_t index = 0; index < helper_count; index++) {
        waiting[index] = info->nodes[statements + index].predecessors;
    }
    int64_t capacity = (int64_t)count + 1;
    int32_t *plan = allocate_bytes((size_t)capacity * sizeof(int32_t));
    int64_t length = 0;
    // The nodes whose helpers are still to look at, deepest last.
    int32_t *stack = allocate_bytes((size_t)count * sizeof(int32_t) + 1);
    int32_t *positions = allocate_bytes((size_t)count * sizeof(int32_t) + 1);
    for (int32_t statement = 0; statement <= statements; statement++) {
        int32_t depth = 0;
        if (statement < statements) {
            plan[++length] = statement;
            stack[0] = statement;
            positions[0] = 0;
            depth = 1;
        } else {
            // Helpers waiting for no statement (run without the ones they
            // release, as before).
            for (int32_t index = 0; index < helper_count; index++) {
                if (waiting[index] != -1) {
                    if (length + 1 >= capacity) {
                        capacity *= 2;
                        plan = realloc(plan, (size_t)capacity * sizeof(int32_t));
                        if (plan == NULL) {
                            out_of_memory();
                        }
                    }
                    plan[++length] = statements + index;
                }
            }
        }
        while (depth > 0) {
            const NodeInfo *node_info = &info->nodes[stack[depth - 1]];
            if (positions[depth - 1] == node_info->successor_count) {
                depth--;
                continue;
            }
            int32_t helper = node_info->successors[positions[depth - 1]++].node;
            if (helper < statements || --waiting[helper - statements] != 0) {
                continue;
            }
            waiting[helper - statements] = -1;
            if (length + 1 >= capacity) {
                capacity *= 2;
                plan = realloc(plan, (size_t)capacity * sizeof(int32_t));
                if (plan == NULL) {
                    out_of_memory();
                }
            }
            plan[++length] = helper;
            if (depth < count) {
                stack[depth] = helper;
                positions[depth] = 0;
                depth++;
            }
        }
    }
    plan[0] = (int32_t)length;
    free(stack);
    free(positions);
    free(waiting);
    return plan;
}

// The block's plan, kept in its profile. Only for blocks the compiler made:
// a block the runtime builds (`keyed_run`) has no helpers and needs none.
static const int32_t *in_order_plan(const BlockInfo *info) {
    int32_t *plan = atomic_load_explicit(&info->profile->order, memory_order_acquire);
    if (plan != NULL) {
        return plan;
    }
    plan = plan_in_order(info);
    int32_t *expected = NULL;
    if (!atomic_compare_exchange_strong_explicit(&info->profile->order, &expected, plan,
                                                 memory_order_acq_rel, memory_order_acquire)) {
        // Another thread kept its own, which is the same.
        free(plan);
        plan = expected;
    }
    return plan;
}

// Runs a block's nodes in source order on this thread, returning like
// `run_on_pool`. No node runs elsewhere, so nothing here is shared, and a
// panic in a node goes straight up: the nodes before it are done, and the
// ones after it would be skipped. With more than one thread, one run in 256
// times each node, to learn what the pool could gain; with one thread there
// is nothing to learn, and a run is a loop of calls.
static int32_t run_in_order(const BlockInfo *info, void *frame) {
    if (statistics) {
        atomic_fetch_add(&sequential_blocks, 1);
        atomic_fetch_add(&nodes_run, info->node_count);
        if (node_depth++ == 0) {
            become_busy();
        }
    }
    int32_t count = info->node_count;
    int32_t statements = info->statement_count;
    const NodeInfo *nodes = info->nodes;
    const int32_t *plan = NULL;
    int32_t *own_plan = NULL;
    if (statements < count) {
        if (info->profile != NULL) {
            plan = in_order_plan(info);
        } else {
            plan = own_plan = plan_in_order(info);
        }
    }
    int32_t steps = plan != NULL ? plan[0] : count;
    Block block;
    block.info = info;
    block.frame = frame;
    block.parallel = false;
    int32_t exit = -1;
    bool timed = info->profile != NULL && thread_count > 1 && !serial_thread &&
                 (check_in_order || (tick & 255) == 0);
    check_in_order = false;
    if (!timed) {
        for (int32_t step = 0; step < steps; step++) {
            int32_t node = plan != NULL ? plan[step + 1] : step;
            if (nodes[node].run(frame, &block, node) != 0 && node < statements) {
                exit = node;
                break;
            }
        }
    } else {
        // Two numbers a node: its work, and room for `parallel_gain`.
        // On the stack when small, as a panic leaves without freeing.
        _Alignas(8) char few[256];
        size_t bytes = (size_t)count * 2 * sizeof(int64_t);
        int64_t *work = bytes <= sizeof(few) ? (int64_t *)few : allocate_bytes(bytes);
        memset(work, 0, (size_t)count * sizeof(int64_t));
        int64_t begun = now();
        for (int32_t step = 0; step < steps; step++) {
            int32_t node = plan != NULL ? plan[step + 1] : step;
            int64_t started = now();
            int64_t outer_waited = waited;
            int64_t outer_awaited = awaited_work;
            int32_t result = nodes[node].run(frame, &block, node);
            work[node] = now() - started - (waited - outer_waited) + (awaited_work - outer_awaited);
            if (result != 0 && node < statements) {
                exit = node;
                break;
            }
        }
        int64_t ended = now();
        int64_t gain = parallel_gain(info, work, work + count);
        record_run(info->profile, gain);
        record_depth(info->profile, stack_depth(), gain);
        record_time(&info->profile->order_time, ended - begun);
        if (work != (int64_t *)few) {
            free(work);
        }
    }
    free(own_plan);
    if (statistics && --node_depth == 0) {
        atomic_fetch_sub(&busy_threads, 1);
    }
    return exit;
}

// Runs a block's nodes on the pool and returns the index of the node
// through which the function leaves, or -1 when every node finished. A
// panic in a node is raised again here, once the nodes before it are done.
static int32_t run_on_pool(const BlockInfo *info, void *frame) {
    if (statistics) {
        atomic_fetch_add(&parallel_blocks, 1);
    }
    bool split = running_split;
    running_split = false;
    int32_t count = info->node_count;
    Block block;
    block.info = info;
    block.frame = frame;
    block.parallel = true;
    block.depth = stack_depth();
    block.owner = thread_index;
    block.limit = current_limit;
#ifdef DESTRIER_OBSERVE
    block.trace = trace_current;
#endif
    atomic_init(&block.exit_index, INT32_MAX);
    atomic_init(&block.remaining, count);
    atomic_init(&block.work, 0);
    // Per node: its work and a number for `parallel_gain`, the panic
    // message, the edges it waits for and its status; then per edge.
    size_t node_bytes = (size_t)count * (2 * sizeof(int64_t) + sizeof(char *) +
                                         sizeof(_Atomic int32_t) + sizeof(int8_t));
    size_t bytes = node_bytes + (size_t)info->edge_count * sizeof(_Atomic bool) + 1;
    _Alignas(8) char few[512];
    char *memory = bytes <= sizeof(few) ? few : allocate_bytes(bytes);
    char *next = memory;
    block.node_work = (int64_t *)next;
    next += (size_t)count * 2 * sizeof(int64_t);
    block.panic_messages = (char **)next;
    next += (size_t)count * sizeof(char *);
    block.waiting = (_Atomic int32_t *)next;
    next += (size_t)count * sizeof(_Atomic int32_t);
    block.status = (int8_t *)next;
    block.released = (_Atomic bool *)(memory + node_bytes);
    for (int32_t node = 0; node < count; node++) {
        block.node_work[node] = 0;
        block.panic_messages[node] = NULL;
        atomic_init(&block.waiting[node], info->nodes[node].predecessors);
    }
    for (int32_t edge = 0; edge < info->edge_count; edge++) {
        atomic_init(&block.released[edge], false);
    }

    // Other threads may touch objects from now on (see `destrier_sharing`).
    sharing_begin();
    // Pushed last to first, so this thread takes them in source order and
    // other threads steal from the end.
    for (int32_t node = count - 1; node >= 0; node--) {
        if (info->nodes[node].predecessors == 0) {
            push_task(&block, node, false);
        }
    }
    int64_t started = now();
    // Waiting for the parts of a split statement, this thread runs only
    // nodes as deep as them: a shallower node (another item of a `map`
    // around the recursion, say) could keep it long after its own block is
    // done, holding up whatever waits for the statement.
    help_until_done(&block.remaining, false, split ? block.depth : INT64_MIN);
    sharing_end();
    int64_t taken = now() - started;
    waited += taken;
    awaited_work += atomic_load_explicit(&block.work, memory_order_relaxed);
    if (info->profile != NULL) {
        int64_t gain = parallel_gain(info, block.node_work, block.node_work + count);
        // Only the first runs, and those showing less than was thought: see
        // `WORTH_CHECKING`.
        int64_t average = atomic_load_explicit(&info->profile->average, memory_order_relaxed);
        if (gain < average || average >= WORTH_CHECKING ||
            atomic_load_explicit(&info->profile->runs, memory_order_relaxed) < 4) {
            record_run(info->profile, gain);
        }
        record_depth(info->profile, block.depth, gain);
        if (!split && average < WORTH_CHECKING) {
            record_time(&info->profile->pool_time, taken);
        }
    }

    int32_t winner = atomic_load(&block.exit_index);
    char *raised = NULL;
    for (int32_t node = 0; node < count; node++) {
        if (node == winner && block.status[node] == NODE_PANICKED) {
            raised = block.panic_messages[node];
        } else {
            free(block.panic_messages[node]);
        }
    }
    if (memory != few) {
        free(memory);
    }
    if (raised != NULL) {
        raise_panic(raised);
    }
    return winner == INT32_MAX ? -1 : winner;
}

// ----- The first of several to finish -------------------------------------------
//
// `destrier_first_finished` runs each function of a list on a thread of its
// own, waits for the first to finish or for the time limit, and gives a list
// of that one result, or an empty one past the limit. It never waits for the
// others: what an effect already started does goes on behind the program, on
// its thread, which ends once that effect is done. Such a thread has a slot
// of the pool while one is free, so that the blocks of its work use the pool;
// without one (or for a server's handler), they run in order.
//
// Inside `atomic`, effects belong to the group of the thread that opened it.
// There the functions run on that thread, one after the other until one
// finishes, and the limit is looked at before each effect. A page has one
// thread, and does the same.

typedef struct Race {
    pthread_mutex_t lock;
    pthread_cond_t changed;
    int32_t holders;    // threads and the caller, under `lock`
    bool wanted;        // the caller still waits
    bool finished;
    List *result;       // of the one that finished, or NULL when it panicked
    char *panic;
    const TypeInfo *info;
} Race;

typedef struct Racer {
    Race *race;
    Closure *work;
    Adapter0 adapter;
    Limit *limit;
    int slot;     // of the pool, or 0
    bool serial;  // its blocks run in order
#ifdef DESTRIER_OBSERVE
    // A copy: the work may outlive the span it was started in.
    TraceContext trace;
    bool traced;
#endif
} Racer;

#ifndef DESTRIER_WEB
static pthread_mutex_t guest_lock = PTHREAD_MUTEX_INITIALIZER;
static bool guest_used[MOST_GUESTS];
#endif

static Limit *limit_begin(Limit *outer) {
    Limit *limit = allocate_bytes(sizeof(Limit));
    limit->outer = outer;
    atomic_init(&limit->holders, 1);
    atomic_init(&limit->over, false);
    limit->deadline = INT64_MAX;
    if (outer != NULL) {
        atomic_fetch_add(&outer->holders, 1);
    }
    return limit;
}

static void limit_end(Limit *limit) {
    while (limit != NULL && atomic_fetch_sub(&limit->holders, 1) == 1) {
        Limit *outer = limit->outer;
        free(limit);
        limit = outer;
    }
}

// Runs `work` under `limit`: a list of its result, or NULL with the message
// it left with in `panic`.
static List *limit_run(Closure *work, Adapter0 adapter, const TypeInfo *info, Limit *limit,
                       char **panic) {
    List *result = destrier_list_new(info, 1);
    result->length = 0;
    Limit *outer = current_limit;
#ifdef DESTRIER_WEB
    current_limit = limit;
    adapter(work, result->data);
    current_limit = outer;
    result->length = 1;
    *panic = NULL;
    return result;
#else
    Group *group = current_group;
    Boundary here;
    here.outer = boundary;
    here.stays = stays_here;
    if (sigsetjmp(here.jump, 0) == 0) {
        boundary = &here;
        current_limit = limit;
        adapter(work, result->data);
        current_limit = outer;
        boundary = here.outer;
        result->length = 1;
        return result;
    }
    boundary = here.outer;
    current_limit = outer;
    // What it held is not given back, as after any panic.
    atomic_store(&limit_left, true);
    while (current_group != group) {
        destrier_atomic_abort();
    }
    draining = false;
    pending_count = 0;
    *panic = panic_message;
    panic_message = NULL;
    destrier_release(result);
    return NULL;
#endif
}

static List *limit_in_order(List *works, Adapter0 adapter, const TypeInfo *info,
                            int64_t deadline) {
    Limit *limit = limit_begin(current_limit);
    limit->deadline = deadline;
    char *panic = NULL;
    List *result =
        limit_run(((Closure **)works->data)[0], adapter, info, limit, &panic);
    bool late = now() >= deadline;
    limit_end(limit);
    if (result == NULL && !(is_limit(panic) && !limit_over(current_limit))) {
        destrier_release(works);
        raise_panic(panic);
    }
    if (result == NULL || late) {
        free(panic);
        destrier_release(result);
        result = destrier_list_new(info, 0);
    }
    destrier_release(works);
    return result;
}

#ifndef DESTRIER_WEB
static void race_leave(Race *race) {
    // Called with the lock.
    bool last = --race->holders == 0;
    pthread_mutex_unlock(&race->lock);
    if (last) {
        pthread_mutex_destroy(&race->lock);
        pthread_cond_destroy(&race->changed);
        free(race);
    }
}

// A slot of the pool for a thread about to start, or 0.
static int guest_enter(void) {
    int slot = 0;
    pthread_mutex_lock(&guest_lock);
    for (int index = 0; index < MOST_GUESTS && slot == 0; index++) {
        if (!guest_used[index]) {
            guest_used[index] = true;
            slot = first_guest + index;
            if (slot >= slot_count) {
                slot_count = slot + 1;
            }
        }
    }
    pthread_mutex_unlock(&guest_lock);
    return slot;
}

static void guest_leave(int slot) {
    if (slot != 0) {
        pthread_mutex_lock(&guest_lock);
        guest_used[slot - first_guest] = false;
        pthread_mutex_unlock(&guest_lock);
    }
}

static void *racer_main(void *argument) {
    Racer *racer = argument;
    Race *race = racer->race;
    thread_index = racer->slot;
    serial_thread = racer->serial || racer->slot == 0;
#ifdef DESTRIER_OBSERVE
    trace_current = racer->traced ? &racer->trace : NULL;
#endif
    prepare_thread_stack();
    if (!serial_thread) {
        atomic_fetch_add(&running_threads, 1);
    }
    char *panic = NULL;
    List *result = limit_run(racer->work, racer->adapter, race->info, racer->limit, &panic);
    destrier_release(racer->work);
    if (serial_thread) {
        // Before the caller, and the program, may go on.
        serial_thread_end();
    }
    pthread_mutex_lock(&race->lock);
    if (race->wanted && !race->finished) {
        race->finished = true;
        race->result = result;
        race->panic = panic;
        result = NULL;
        panic = NULL;
        pthread_cond_signal(&race->changed);
    }
    race_leave(race);
    destrier_release(result);
    free(panic);
    limit_end(racer->limit);
    if (serial_thread) {
        serial_thread_end();
    } else {
        atomic_fetch_sub(&running_threads, 1);
    }
    guest_leave(racer->slot);
    free(racer);
    return NULL;
}

// Waits for `changed` until `deadline` (`now()`); false once it passed.
static bool race_wait(Race *race, int64_t deadline) {
    if (deadline == INT64_MAX) {
        pthread_cond_wait(&race->changed, &race->lock);
        return true;
    }
    int64_t left = deadline - now();
    if (left <= 0) {
        return false;
    }
    struct timespec until;
    clock_gettime(CLOCK_REALTIME, &until);
    // In steps, as the system's clock may be set meanwhile.
    int64_t step = left < 1000000000 ? left : 1000000000;
    until.tv_nsec += (long)(step % 1000000000);
    until.tv_sec += (time_t)(step / 1000000000 + until.tv_nsec / 1000000000);
    until.tv_nsec %= 1000000000;
    pthread_cond_timedwait(&race->changed, &race->lock, &until);
    return true;
}
#endif

// `measure(work)`: calls the one function of `works` once, or, when `dst
// bench` runs the program, again and again: it then writes how many calls
// took how many nanoseconds, a sample a line.
void destrier_measured(List *works, Adapter0 adapter, const TypeInfo *info) {
    enum { SAMPLES = 60 };
    const int64_t millisecond = 1000000;
    Closure *work = ((Closure **)works->data)[0];
    char *result = calloc(1, (size_t)info->size + 16);
    const char *path = getenv("DESTRIER_BENCHMARK_REPORT");
    if (path == NULL) {
        adapter(work, result);
        slot_release(info, result);
        free(result);
        return;
    }
    int64_t calls = 1, measured = 0;
    int64_t took[SAMPLES], begun = now();
    // Warm up for a tenth of a second at least, making samples longer until
    // each takes ten milliseconds; then for a second, ten samples at least.
    bool warm = false;
    while (measured < SAMPLES && (measured < 10 || now() - begun < 1000 * millisecond)) {
        int64_t start = now();
        for (int64_t call = 0; call < calls; call++) {
            adapter(work, result);
            slot_release(info, result);
        }
        int64_t end = now(), time = end - start > 0 ? end - start : 1;
        if (warm) {
            took[measured++] = time;
            continue;
        }
        if (time < 10 * millisecond) {
            int64_t wanted = calls * (12 * millisecond) / time + 1;
            calls = wanted < calls * 10 ? wanted : calls * 10;
        } else if (end - begun >= 100 * millisecond) {
            warm = true;
            begun = end;
        }
    }
    free(result);
    FILE *report = fopen(path, "w");
    if (report != NULL) {
        for (int64_t sample = 0; sample < measured; sample++) {
            fprintf(report, "%" PRId64 " %" PRId64 "\n", calls, took[sample]);
        }
        fclose(report);
    }
}

// Takes `works`, a list of functions. `limit_word`: nanoseconds, or below
// zero for no limit.
List *destrier_first_finished(List *works, int64_t limit_word, Adapter0 adapter,
                              const TypeInfo *info) {
    if (works->length == 0) {
        destrier_release(works);
        destrier_panic_text("`first_of` was given nothing to run");
    }
    int64_t deadline = INT64_MAX;
    if (is_small(limit_word) && limit_word >= 0) {
        int64_t moment = now();
        int64_t limit = limit_word >> 1;
        deadline = limit < INT64_MAX - moment ? moment + limit : INT64_MAX;
    }
#ifdef DESTRIER_WEB
    return limit_in_order(works, adapter, info, deadline);
#else
    if (in_atomic_group()) {
        return limit_in_order(works, adapter, info, deadline);
    }
    ensure_pool();
    destrier_sharing_forever();
    int64_t count = works->length;
    Race *race = allocate_bytes(sizeof(Race));
    memset(race, 0, sizeof(Race));
    pthread_mutex_init(&race->lock, NULL);
    pthread_cond_init(&race->changed, NULL);
    race->holders = 1;
    race->wanted = true;
    race->info = info;
    Limit *limit = limit_begin(current_limit);
    limit->deadline = deadline;
    pthread_attr_t attributes;
    pthread_attr_init(&attributes);
    pthread_attr_setdetachstate(&attributes, PTHREAD_CREATE_DETACHED);
    pthread_attr_setstacksize(&attributes, (size_t)256 * 1024 * 1024);
    bool started = true;
    for (int64_t index = 0; index < count && started; index++) {
        Racer *racer = allocate_bytes(sizeof(Racer));
        racer->race = race;
        racer->work = ((Closure **)works->data)[index];
        destrier_retain(racer->work);
        racer->adapter = adapter;
        racer->limit = limit;
#ifdef DESTRIER_OBSERVE
        racer->traced = trace_current != NULL;
        if (racer->traced) {
            racer->trace = *trace_current;
            racer->trace.route = NULL;
        }
#endif
        atomic_fetch_add(&limit->holders, 1);
        racer->serial = serial_thread || stays_here > 0;
        racer->slot = racer->serial ? 0 : guest_enter();
        pthread_mutex_lock(&race->lock);
        race->holders++;
        pthread_mutex_unlock(&race->lock);
        pthread_t thread;
        if (pthread_create(&thread, &attributes, racer_main, racer) != 0) {
            started = index > 0;
            pthread_mutex_lock(&race->lock);
            race->holders--;
            pthread_mutex_unlock(&race->lock);
            destrier_release(racer->work);
            limit_end(limit);
            guest_leave(racer->slot);
            free(racer);
            break;
        }
    }
    pthread_attr_destroy(&attributes);
    if (!started) {
        limit_end(limit);
        pthread_mutex_lock(&race->lock);
        race_leave(race);
        destrier_release(works);
        destrier_panic_text("the system gave no thread for `within` or `first_of`");
    }
    destrier_release(works);
    int64_t waiting = now();
    pthread_mutex_lock(&race->lock);
    while (!race->finished && race_wait(race, deadline)) {
    }
    race->wanted = false;
    List *result = race->result;
    char *panic = race->panic;
    bool finished = race->finished;
    if (!finished) {
        // Something of it goes on, and holds what it holds.
        atomic_store(&limit_left, true);
    }
    if (race->holders > 1) {
        atomic_store(&limit_left, true);
    }
    race_leave(race);
    waited += now() - waiting;
    atomic_store_explicit(&limit->over, true, memory_order_release);
    limit_end(limit);
    if (panic != NULL && !(is_limit(panic) && !limit_over(current_limit))) {
        raise_panic(panic);
    }
    free(panic);
    return result != NULL ? result : destrier_list_new(info, 0);
#endif
}

// Called by a node once it has chosen a branch that does not act on the
// targets of these edges: the nodes waiting for it on them may start now.
void destrier_release_edges(Block *block, int32_t node, const Successor *successors, int32_t count) {
    (void)node;
    if (!block->parallel) {
        return;
    }
    for (int32_t index = 0; index < count; index++) {
        // The node goes on running: wake a thread for what it releases.
        if (release_edge(block, successors[index], true) && statistics) {
            atomic_fetch_add(&edges_dropped, 1);
        }
    }
}

// Lexically normalizes a path the way the compiler normalizes literal paths
// (`normalize_path` in graph.rs): drops `.` and empty parts, resolves `..`
// against the part before it, and makes a relative path absolute against
// the working directory. Symbolic links are not followed.
static char *normalized_path(const char *path) {
    char *joined;
    if (path[0] == '/') {
        joined = strdup(path);
    } else {
        char *directory = getcwd(NULL, 0);
        if (directory == NULL) {
            directory = strdup(".");
        }
        size_t length = strlen(directory) + strlen(path) + 2;
        joined = allocate_bytes(length);
        snprintf(joined, length, "%s/%s", directory, path);
        free(directory);
    }
    size_t length = strlen(joined);
    char *result = allocate_bytes(length + 2);
    size_t used = 0;  // `result` holds "/a/b" without a trailing slash
    char *part = joined;
    while (*part != '\0') {
        while (*part == '/') {
            part++;
        }
        char *end = part;
        while (*end != '\0' && *end != '/') {
            end++;
        }
        size_t size = (size_t)(end - part);
        if (size == 0 || (size == 1 && part[0] == '.')) {
            // nothing
        } else if (size == 2 && part[0] == '.' && part[1] == '.') {
            while (used > 0 && result[used - 1] != '/') {
                used--;
            }
            if (used > 0) {
                used--;  // the slash before the removed part
            }
        } else {
            result[used++] = '/';
            memcpy(result + used, part, size);
            used += size;
        }
        part = end;
    }
    if (used == 0) {
        result[used++] = '/';
    }
    result[used] = '\0';
    free(joined);
    return result;
}

// Whether the normalized path `inner` is inside the normalized folder `outer`.
static bool path_inside(const char *inner, const char *outer) {
    size_t length = strlen(outer);
    if (strcmp(outer, "/") == 0) {
        return strcmp(inner, "/") != 0;
    }
    return strncmp(inner, outer, length) == 0 && inner[length] == '/';
}

// Whether two paths name the same file, for a `maybe` edge between two
// effects on files whose paths are only known at run time.
bool destrier_same_file(const String *first, const String *second) {
    if (first->length == second->length && memcmp(first->bytes, second->bytes, (size_t)first->length) == 0) {
        return true;
    }
    char *a = normalized_path(first->bytes);
    char *b = normalized_path(second->bytes);
    // A folder and a file in it count as the same target.
    bool same = strcmp(a, b) == 0 || path_inside(a, b) || path_inside(b, a);
    free(a);
    free(b);
    return same;
}

// ----- Collections on the pool -----------------------------------------------
//
// `map` and `filter` with a function the compiler knows to be pure (given a
// profile) call it on many elements at once. Each element's call catches its
// own panic, which is raised when the element is reached in order, so a
// program sees the same panic as when the calls run one by one. Generators
// whose values are pure all the way to their source compute them ahead in
// batches; the batches grow up to 1024 values.

typedef struct Batch {
    Closure *function;
    void *adapter;
    char *arguments;  // moved into the calls, or borrowed when `copied` is set
    int64_t argument_size;
    char *results;
    int64_t result_size;
    int64_t count;
    int64_t chunk;
    // Per element: the message of its panic, or NULL. NULL until a call
    // panics when no array was given (a million elements made it 8 MB).
    _Atomic(char **) panics;
    // When set, each call gets a retained copy of its argument, made by the
    // thread running it (the elements of a list stay in the list).
    const TypeInfo *copied;
    // When set, the calls of a chunk run as one loop (see `Bulk`).
    Bulk bulk;
} Batch;

static char **no_panics(int64_t count);

static void batch_panicked(Batch *batch, int64_t index, char *message) {
    char **panics = atomic_load(&batch->panics);
    if (panics == NULL) {
        char **fresh = no_panics(batch->count);
        if (atomic_compare_exchange_strong(&batch->panics, &panics, fresh)) {
            panics = fresh;
        } else {
            free(fresh);
        }
    }
    panics[index] = message;
}

// Runs the calls of one chunk. One jump point serves the whole chunk: a
// panic records its message at the element that raised it and the calls go
// on from the next element (a jump point per call cost more than the call
// in a `map` over a short function).
static int32_t batch_chunk(void *frame, Block *block, int32_t node) {
    (void)block;
    Batch *batch = frame;
    int64_t first = (int64_t)node * batch->chunk;
    int64_t last = first + batch->chunk < batch->count ? first + batch->chunk : batch->count;
    Adapter1 adapter = (Adapter1)batch->adapter;
    const TypeInfo *copied = batch->copied;
    int64_t size = batch->argument_size;
    _Alignas(16) char copy[size > 0 ? size : 1];
    volatile int64_t next = first;  // read again after a panic jumps back
    Boundary here;
    here.outer = boundary;
    here.stays = stays_here;
    while (next < last) {
        if (sigsetjmp(here.jump, 0) == 0) {
            boundary = &here;
            if (batch->bulk != NULL) {
                batch->bulk(batch->function, batch->arguments, size, batch->results,
                            batch->result_size, next, last, &next, copied != NULL);
                next = last;
                continue;
            }
            for (int64_t index = next; index < last; index++) {
                next = index;
                char *argument = batch->arguments + index * size;
                if (copied != NULL) {
                    memcpy(copy, argument, (size_t)size);
                    if (copied->retain != NULL) {
                        copied->retain(copy);
                    }
                    argument = copy;
                }
                adapter(batch->function, argument, batch->results + index * batch->result_size);
            }
            next = last;
        } else {
            batch_panicked(batch, next, panic_message);
            panic_message = NULL;
            next = next + 1;
        }
    }
    boundary = here.outer;
    return 0;
}

// Whether this thread's blocks and batches can only run here: the pool has
// one thread, or the thread is outside it. Then nothing is timed, and a
// `map` or `filter` over a list is a plain loop.
static inline bool runs_alone(void) {
    ensure_pool();
    sharing_check();
    return thread_count <= 1 || serial_thread || stays_here > 0;
}

// Below this many nanoseconds of work in its calls, a batch runs on the
// calling thread. Higher than for blocks: a batch is handed out again each
// time a generator refills, and a batch of 1024 calls of 25 to 30 ns each
// (a `for` over a range calling a short function) ran slower on the pool
// than alone.
#define BATCH_WORTH_SPLITTING (4 * WORTH_SPLITTING)

// ----- Calls that slow each other down ----------------------------------------
//
// Calls that count references to the same few objects, or write the same
// cache line in another way, can take longer on four threads than one after
// the other, and measured on the pool they only look like more work. So a
// `map` or a `fold` first runs two of its parts alone and some on every
// thread: when even the fastest of those took nearly as many times longer as
// there are threads, the rest runs here, and so do the next runs (one in 64
// tries again).

#define CROWDED 1
#define PART_TELLS 500000

static _Thread_local uint32_t crowd_tick;

static bool stays_crowded(BlockProfile *profile) {
    return atomic_load_explicit(&profile->depth_limit, memory_order_relaxed) == CROWDED &&
           (++crowd_tick & 63) != 0;
}

// Whether this run on the pool finds out: the first, one trying again, and
// one in 256.
static bool crowding_unknown(BlockProfile *profile) {
    return atomic_load_explicit(&profile->runs, memory_order_relaxed) == 0 ||
           atomic_load_explicit(&profile->depth_limit, memory_order_relaxed) == CROWDED ||
           (++crowd_tick & 255) == 0;
}

// How many parts to cut `count` calls in: more for a run that finds out, as
// the two run alone are work the other threads wait for.
static int64_t parts_of(int64_t count, BlockProfile *profile, int64_t most) {
    int64_t parts = (int64_t)thread_count * (crowding_unknown(profile) ? 32 : 4);
    if (parts > most) {
        parts = most;
    }
    return parts < count ? parts : count;
}

typedef struct Parts {
    NodeFunction run;
    void *frame;
    const int32_t *which;  // the part each node runs
    int64_t *times;        // of each part, in nanoseconds
} Parts;

static int32_t run_part(void *frame, Block *block, int32_t node) {
    Parts *parts = frame;
    int32_t part = parts->which[node];
    int64_t started = now();
    parts->run(parts->frame, block, part);
    parts->times[part] = now() - started;
    return 0;
}

static void run_parts(Parts *parts, int64_t count) {
    if (count == 0) {
        return;
    }
    NodeInfo *nodes = allocate_bytes((size_t)count * sizeof(NodeInfo));
    for (int64_t index = 0; index < count; index++) {
        nodes[index] = (NodeInfo){run_part, 0, 0, NULL};
    }
    BlockInfo info = {(int32_t)count, 0, nodes, NULL, (int32_t)count};
    run_on_pool(&info, parts);
    free(nodes);
}

// Runs `count` parts, each by `run(frame, block, part)`, which never leaves
// by a panic.
static void run_chunks(NodeFunction run, void *frame, int64_t count, BlockProfile *profile) {
    int32_t *which = allocate_bytes((size_t)count * sizeof(int32_t));
    int64_t *times = allocate_bytes((size_t)count * sizeof(int64_t));
    Parts parts = {run, frame, which, times};
    int64_t together = (int64_t)thread_count * 4;
    if (count < together * 2) {
        for (int64_t index = 0; index < count; index++) {
            which[index] = (int32_t)index;
        }
        run_parts(&parts, count);
        free(which);
        free(times);
        return;
    }
    // The parts run alone are apart from each other, as calls may grow
    // longer along a list.
    int32_t first = (int32_t)(count / 3);
    int32_t second = (int32_t)(2 * count / 3);
    int64_t left = 0;
    for (int32_t index = 0; index < count; index++) {
        if (index != first && index != second) {
            which[left++] = index;
        }
    }
    int32_t alone[2] = {first, second};
    Parts pair = {run, frame, alone, times};
    sharing_check();
    stays_here++;
    run_part(&pair, NULL, 0);
    run_part(&pair, NULL, 1);
    stays_here--;
    int64_t longest = times[first] > times[second] ? times[first] : times[second];
    // One part for each thread tells enough once a part takes far longer
    // than waking a thread: calls that slow each other down may take ten
    // times as long, and the parts tried would then cost as much as all the
    // others alone.
    if (longest >= PART_TELLS) {
        together = thread_count;
    }
    run_parts(&parts, together);
    int64_t fastest = INT64_MAX;
    for (int64_t index = 0; index < together; index++) {
        if (times[which[index]] < fastest) {
            fastest = times[which[index]];
        }
    }
    bool crowded = longest >= WORTH_SPLITTING / 4 && fastest * 5 > longest * thread_count * 4;
    int64_t limit = crowded ? CROWDED : 0;
    if (atomic_load_explicit(&profile->depth_limit, memory_order_relaxed) != limit) {
        atomic_store_explicit(&profile->depth_limit, limit, memory_order_relaxed);
    }
    parts.which = which + together;
    if (crowded) {
        stays_here++;
        for (int64_t index = 0; index < left - together; index++) {
            sharing_check();
            run_part(&parts, NULL, (int32_t)index);
        }
        stays_here--;
    } else {
        run_parts(&parts, left - together);
    }
    free(which);
    free(times);
}

// Whether `count` calls whose profile holds the average work of one call
// should run on the pool: the pool has room, and their first runs, or
// enough work in all.
static bool batch_wanted(BlockProfile *profile, int64_t count) {
    if (count < 2 || runs_alone() ||
        atomic_load_explicit(&queued, memory_order_relaxed) >= thread_count ||
        stays_crowded(profile)) {
        return false;
    }
    int64_t runs = atomic_load_explicit(&profile->runs, memory_order_relaxed);
    int64_t average = atomic_load_explicit(&profile->average, memory_order_relaxed);
    return runs < 4 || average * count >= BATCH_WORTH_SPLITTING;
}

// Runs the calls of a batch, on the pool when the calls are long enough.
// The profile holds the average work of one call.
static void run_batch(Batch *batch, BlockProfile *profile) {
    ensure_pool();
    if (runs_alone()) {
        // Nothing to learn: the calls run here whatever they cost.
        batch->chunk = batch->count;
        batch_chunk(batch, NULL, 0);
        return;
    }
    bool parallel = batch_wanted(profile, batch->count);
    int64_t started = now();
    int64_t outer_waited = waited;
    int64_t outer_awaited = awaited_work;
    if (parallel) {
        int64_t chunks = parts_of(batch->count, profile, batch->count);
        batch->chunk = (batch->count + chunks - 1) / chunks;
        chunks = (batch->count + batch->chunk - 1) / batch->chunk;
        run_chunks(batch_chunk, batch, chunks, profile);
    } else {
        batch->chunk = batch->count;
        batch_chunk(batch, NULL, 0);
    }
    // The work of the calls, not the time they took: on the pool they
    // overlap, and the time would make them look shorter than they are.
    int64_t work = now() - started - (waited - outer_waited) + (awaited_work - outer_awaited);
    record_average(profile, work / batch->count, 0, BATCH_WORTH_SPLITTING / batch->count);
}

// Raises the first panic of a batch, after freeing the other messages.
// Raises the first panic of a batch whose panics array it made, after
// freeing the array and the other messages.
static void raise_first_panic(Batch *batch) {
    char **panics = atomic_load(&batch->panics);
    if (panics == NULL) {
        return;
    }
    char *first = NULL;
    for (int64_t index = 0; index < batch->count; index++) {
        if (panics[index] == NULL) {
            continue;
        }
        if (first == NULL) {
            first = panics[index];
        } else {
            free(panics[index]);
        }
    }
    free(panics);
    raise_panic(first);
}

// Copies of a list's elements, each retained, to move into calls.
static char *retained_copies(List *list) {
    int64_t size = list->element->size;
    char *copies = allocate_bytes((size_t)(list->length * size) + 1);
    memcpy(copies, list->data, (size_t)(list->length * size));
    if (list->element->retain != NULL) {
        for (int64_t index = 0; index < list->length; index++) {
            slot_retain(list->element, copies + index * size);
        }
    }
    return copies;
}

static char **no_panics(int64_t count) {
    char **panics = calloc((size_t)count + 1, sizeof(char *));
    if (panics == NULL) {
        out_of_memory();
    }
    return panics;
}

// See `destrier_generator_to_list`.
static List *mapped_range_to_list(Mapped *mapped, int64_t first, int64_t count) {
    const TypeInfo *element = mapped->generator.element;
    List *list = destrier_list_new(element, count);
    list->length = 0;
    int64_t window = count < 65536 ? count : 65536;
    int64_t *arguments = allocate_bytes((size_t)window * sizeof(int64_t));
    for (int64_t done = 0; done < count;) {
        int64_t size = count - done < window ? count - done : window;
        for (int64_t index = 0; index < size; index++) {
            arguments[index] = small_word(first + done + index);
        }
        Batch batch = {mapped->function, mapped->adapter, (char *)arguments, sizeof(int64_t),
                       list->data + done * element->size, element->size, size, 0,
                       no_panics(size), NULL, mapped->bulk};
        run_batch(&batch, mapped->profile);
        for (int64_t index = 0; index < size; index++) {
            if (batch.panics[index] == NULL) {
                continue;
            }
            // As the values are handed out in order: those before the
            // panic are in the list, those after it are dropped.
            list->length = done + index;
            for (int64_t later = index + 1; later < size; later++) {
                if (batch.panics[later] != NULL) {
                    free(batch.panics[later]);
                    batch.panics[later] = NULL;
                } else if (element->release != NULL) {
                    element->release(list->data + (done + later) * element->size);
                }
            }
            char *message = batch.panics[index];
            free(batch.panics);
            free(arguments);
            destrier_release(list);
            raise_panic(message);
        }
        free(batch.panics);
        done += size;
        list->length = done;
    }
    free(arguments);
    return list;
}

// ----- Folds on the pool ------------------------------------------------------
//
// A `fold` whose function adds (or multiplies) a pure value of each item to
// the total, `total + f(item)` on `Int`, can fold parts of its items apart
// and add the parts' totals at the end: the result is the same number, as
// `+` and `*` on `Int` never round and do not care about grouping or order
// (see src/codegen/fold.rs). The compiler asks `destrier_fold_chunks` how
// many parts to make; for more than one, it calls `destrier_fold_run` with a
// function folding one part, starting from `0` (or `1`), into `out`.

typedef void (*FoldChunk)(void *frame, int64_t chunk, void *out);

typedef struct FoldRun {
    void *frame;
    FoldChunk chunk;
    char *partials;
    int64_t size;
    char **panics;  // per part: the message of its panic, or NULL
} FoldRun;

static int32_t fold_chunk_node(void *frame, Block *block, int32_t node) {
    (void)block;
    FoldRun *run = frame;
    Boundary here;
    here.outer = boundary;
    here.stays = stays_here;
    if (sigsetjmp(here.jump, 0) == 0) {
        boundary = &here;
        run->chunk(run->frame, node, run->partials + (int64_t)node * run->size);
    } else {
        run->panics[node] = panic_message;
        panic_message = NULL;
    }
    boundary = here.outer;
    return 0;
}

// The most parts a fold is cut into.
#define FOLD_MOST_CHUNKS 256

// How many parts to fold `count` items in: 1 (fold them in order) unless
// the pool has room and the fold's past runs held enough work per item
// (the profile holds the average work of one item, as for `map`).
int64_t destrier_fold_chunks(int64_t count, BlockProfile *profile) {
    if (count < 2) {
        return 1;
    }
    ensure_pool();
    if (thread_count <= 1 || serial_thread || stays_here > 0 ||
        atomic_load_explicit(&queued, memory_order_relaxed) >= thread_count ||
        in_atomic_group() || stays_crowded(profile)) {
        return 1;
    }
    int64_t runs = atomic_load_explicit(&profile->runs, memory_order_relaxed);
    int64_t average = atomic_load_explicit(&profile->average, memory_order_relaxed);
    if (runs >= 4 && average * count < BATCH_WORTH_SPLITTING) {
        return 1;
    }
    return parts_of(count, profile, FOLD_MOST_CHUNKS);
}

// Folds `chunks` parts of `count` items on the pool, each part's total
// (owned, of type `total`) stored in the buffer this returns, in order of
// the parts; `destrier_fold_free` frees the buffer. A panic in a part is
// raised once all parts are done: the first part's that panicked, which is
// the panic of the first item that panics, as in order.
void *destrier_fold_run(void *frame, int64_t chunks, FoldChunk chunk, BlockProfile *profile,
                        int64_t count, const TypeInfo *total) {
    ensure_pool();
    char *partials = allocate_bytes((size_t)(chunks * total->size) + 1);
    FoldRun run = {frame, chunk, partials, total->size, no_panics(chunks)};
    int64_t started = now();
    int64_t outer_waited = waited;
    int64_t outer_awaited = awaited_work;
    run_chunks(fold_chunk_node, &run, chunks, profile);
    int64_t work = now() - started - (waited - outer_waited) + (awaited_work - outer_awaited);
    record_average(profile, work / count, 0, BATCH_WORTH_SPLITTING / count);
    char *first = NULL;
    for (int64_t index = 0; index < chunks; index++) {
        if (run.panics[index] == NULL) {
            continue;
        }
        if (first == NULL) {
            first = run.panics[index];
        } else {
            free(run.panics[index]);
        }
    }
    if (first != NULL) {
        for (int64_t index = 0; index < chunks; index++) {
            if (run.panics[index] == NULL && total->release != NULL) {
                total->release(partials + index * total->size);
            }
        }
        free(run.panics);
        free(partials);
        raise_panic(first);
    }
    free(run.panics);
    return partials;
}

void destrier_fold_free(void *partials) {
    free(partials);
}

// A `map` or `filter` over a list that stays on this thread is a plain
// loop, like on one thread: setting up a batch (copies of the elements, a
// slot for each one's panic) cost more than the calls of a short function.
// One such loop in 16 per thread is timed, so that the profile learns when
// the calls grow worth the pool.
static _Thread_local uint32_t list_loops;

typedef struct LoopTiming {
    int64_t started;
    int64_t waited;
    int64_t awaited;
} LoopTiming;

static inline bool loop_timed(LoopTiming *timing) {
    if ((++list_loops & 15) != 0) {
        return false;
    }
    timing->started = now();
    timing->waited = waited;
    timing->awaited = awaited_work;
    return true;
}

static void loop_record(LoopTiming *timing, BlockProfile *profile, int64_t count) {
    int64_t work = now() - timing->started - (waited - timing->waited) +
                   (awaited_work - timing->awaited);
    record_average(profile, work / count, 0, BATCH_WORTH_SPLITTING / count);
}

// `profile` is NULL unless the compiler knows the function is pure.
static List *list_map(List *list, Closure *function, Adapter1 adapter, const TypeInfo *result,
                      BlockProfile *profile, Bulk bulk) {
    if (profile == NULL || list->length < 2 || runs_alone()) {
        return list_map_in_order(list, function, adapter, result, bulk);
    }
    if (!batch_wanted(profile, list->length)) {
        LoopTiming timing;
        bool timed = loop_timed(&timing);
        List *mapped = list_map_in_order(list, function, adapter, result, bulk);
        if (timed) {
            loop_record(&timing, profile, list->length);
        }
        return mapped;
    }
    List *mapped = destrier_list_new(result, list->length);
    memset(mapped->data, 0, (size_t)(list->length * result->size));
    Batch batch = {function,     (void *)adapter, list->data,   list->element->size,
                   mapped->data, result->size,    list->length, 0,
                   NULL,         list->element,   bulk};
    run_batch(&batch, profile);
    raise_first_panic(&batch);
    return mapped;
}

List *destrier_list_map(List *list, Closure *function, Adapter1 adapter, const TypeInfo *result,
                        BlockProfile *profile) {
    return list_map(list, function, adapter, result, profile, NULL);
}

// `map` over a named function, whose calls the compiler gave as one loop.
List *destrier_list_map_bulk(List *list, Closure *function, Adapter1 adapter,
                             const TypeInfo *result, BlockProfile *profile, Bulk bulk) {
    return list_map(list, function, adapter, result, profile, bulk);
}

// Whether each element of `list` passes the test: on the pool when the
// calls are worth it.
static bool *list_passing(List *list, Closure *function, Adapter1 adapter, BlockProfile *profile,
                          Bulk bulk) {
    int64_t size = list->element->size;
    if (profile == NULL || list->length < 2 || runs_alone() ||
        !batch_wanted(profile, list->length)) {
        LoopTiming timing;
        bool timed = profile != NULL && list->length >= 2 && !runs_alone() && loop_timed(&timing);
        bool *keep = allocate_bytes((size_t)list->length + 1);
        volatile int64_t next = 0;
        bulk(function, list->data, size, (char *)keep, sizeof(bool), 0, list->length, &next, 1);
        if (timed) {
            loop_record(&timing, profile, list->length);
        }
        return keep;
    }
    bool *keep = calloc((size_t)list->length, sizeof(bool));
    if (keep == NULL) {
        out_of_memory();
    }
    Batch batch = {function,     (void *)adapter, list->data,    size,
                   (char *)keep, sizeof(bool),    list->length,  0,
                   NULL,         list->element,   bulk};
    run_batch(&batch, profile);
    raise_first_panic(&batch);
    return keep;
}

// How many elements pass a named test, whose calls the compiler gave as one
// loop: `count`, and `filter(...).length()`.
int64_t destrier_list_count_bulk(List *list, Closure *function, Adapter1 adapter,
                                 BlockProfile *profile, Bulk bulk) {
    bool *keep = list_passing(list, function, adapter, profile, bulk);
    int64_t count = 0;
    for (int64_t index = 0; index < list->length; index++) {
        count += keep[index];
    }
    free(keep);
    return count;
}

static List *list_filter(List *list, Closure *function, Adapter1 adapter, BlockProfile *profile,
                         Bulk bulk) {
    if (bulk != NULL) {
        bool *keep = list_passing(list, function, adapter, profile, bulk);
        List *kept = list_kept(list, keep);
        free(keep);
        return kept;
    }
    if (profile == NULL || list->length < 2 || runs_alone()) {
        return list_filter_in_order(list, function, adapter);
    }
    if (!batch_wanted(profile, list->length)) {
        LoopTiming timing;
        bool timed = loop_timed(&timing);
        List *kept = list_filter_in_order(list, function, adapter);
        if (timed) {
            loop_record(&timing, profile, list->length);
        }
        return kept;
    }
    const TypeInfo *element = list->element;
    bool *keep = calloc((size_t)list->length, sizeof(bool));
    if (keep == NULL) {
        out_of_memory();
    }
    Batch batch = {function,     (void *)adapter, list->data,   element->size,
                   (char *)keep, sizeof(bool),    list->length, 0,
                   NULL,         element,         NULL};
    run_batch(&batch, profile);
    raise_first_panic(&batch);
    List *kept = list_kept(list, keep);
    free(keep);
    return kept;
}

// `map` over a named function on a list the caller gives up (a temporary,
// or a binding read for the last time). When nothing else holds the list
// and the results take as much room as the elements, each result goes in
// the slot of its element, which the call takes: no second list.
List *destrier_list_map_owned_bulk(List *list, Closure *function, Adapter1 adapter,
                                   const TypeInfo *result, BlockProfile *profile, Bulk bulk) {
    if (!list_alone(list, 1) || list->element->size != result->size) {
        List *mapped = list_map(list, function, adapter, result, profile, bulk);
        destrier_release(list);
        return mapped;
    }
    // From here the slots hold the results, as each call is made.
    list->element = result;
    int64_t size = result->size;
    if (profile == NULL || list->length < 2 || runs_alone() ||
        !batch_wanted(profile, list->length)) {
        LoopTiming timing;
        bool timed = profile != NULL && list->length >= 2 && !runs_alone() && loop_timed(&timing);
        volatile int64_t next = 0;
        bulk(function, list->data, size, list->data, size, 0, list->length, &next, 0);
        if (timed) {
            loop_record(&timing, profile, list->length);
        }
        return list;
    }
    Batch batch = {function, (void *)adapter, list->data, size, list->data, size, list->length,
                   0,        NULL,            NULL,       bulk};
    run_batch(&batch, profile);
    raise_first_panic(&batch);
    return list;
}

// `filter` over a named function on a list the caller gives up: when
// nothing else holds it, the kept elements move to its front.
List *destrier_list_filter_owned_bulk(List *list, Closure *function, Adapter1 adapter,
                                      BlockProfile *profile, Bulk bulk) {
    if (!list_alone(list, 1) || list->length < 2) {
        List *kept = list_filter(list, function, adapter, profile, bulk);
        destrier_release(list);
        return kept;
    }
    const TypeInfo *element = list->element;
    int64_t size = element->size;
    bool *keep = allocate_bytes((size_t)list->length + 1);
    if (profile == NULL || runs_alone() || !batch_wanted(profile, list->length)) {
        LoopTiming timing;
        bool timed = profile != NULL && !runs_alone() && loop_timed(&timing);
        volatile int64_t next = 0;
        bulk(function, list->data, size, (char *)keep, sizeof(bool), 0, list->length, &next, 1);
        if (timed) {
            loop_record(&timing, profile, list->length);
        }
    } else {
        memset(keep, 0, (size_t)list->length);
        Batch batch = {function,     (void *)adapter, list->data,   size,
                       (char *)keep, sizeof(bool),    list->length, 0,
                       NULL,         element,         bulk};
        run_batch(&batch, profile);
        raise_first_panic(&batch);
    }
    int64_t length = 0;
    if (size == 8) {
        uint64_t *words = (uint64_t *)list->data;
        if (element->release != NULL) {
            for (int64_t index = 0; index < list->length; index++) {
                if (!keep[index]) {
                    slot_release(element, &words[index]);
                }
            }
        }
        for (int64_t index = 0; index < list->length; index++) {
            words[length] = words[index];
            length += keep[index];
        }
    } else {
        for (int64_t index = 0; index < list->length; index++) {
            char *slot = list->data + index * size;
            if (!keep[index]) {
                slot_release(element, slot);
                continue;
            }
            if (length != index) {
                memcpy(list->data + length * size, slot, (size_t)size);
            }
            length++;
        }
    }
    free(keep);
    list->length = length;
    return list;
}

List *destrier_list_filter(List *list, Closure *function, Adapter1 adapter, BlockProfile *profile) {
    return list_filter(list, function, adapter, profile, NULL);
}

// `filter` over a named function, whose calls the compiler gave as one loop.
List *destrier_list_filter_bulk(List *list, Closure *function, Adapter1 adapter,
                                BlockProfile *profile, Bulk bulk) {
    return list_filter(list, function, adapter, profile, bulk);
}


// ----- Items with effects ----------------------------------------------------
//
// `map` with a function that acts on targets, and a `for` statement whose
// body does, run their items at the same time when the items' targets
// differ (spec item 79). The compiler describes the targets of one item as
// keys: a file or URL that is the item itself (the function's parameter or
// the loop's variable), one written in the source, or one computed in the
// body. Before any item starts, each item's keys are compared with those of
// the items before it: two items that may act on the same file or URL, one
// of them writing, become an edge, so the later one waits. The items then
// run as the nodes of a block, which keeps every edge and raises a panic the
// way a block of statements does: the items before it still finish.

typedef struct ItemKey {
    int32_t web;     // 0: a file, 1: a URL
    int32_t write;   // the item may change it (reads may overlap)
    int32_t source;  // 0: the item itself, 1: `literal`, 2: computed in the body
    const char *literal;
} ItemKey;

// One key of one item, ready to compare.
typedef struct ResolvedKey {
    bool web;
    bool write;
    char *name;  // a normalized path or a URL, or NULL when not known
} ResolvedKey;

typedef struct KeyedRun {
    Closure *function;
    Adapter1 adapter;
    char *arguments;  // moved into the calls
    int64_t argument_size;
    char *results;
    int64_t result_size;
} KeyedRun;

static int32_t keyed_item(void *frame, Block *block, int32_t node) {
    (void)block;
    KeyedRun *run = frame;
    run->adapter(run->function, run->arguments + node * run->argument_size,
                 run->results + node * run->result_size);
    return 0;
}

static bool keys_conflict(const ResolvedKey *first, const ResolvedKey *second) {
    if (first->web != second->web || !(first->write || second->write)) {
        return false;
    }
    if (first->name == NULL || second->name == NULL) {
        return true;
    }
    if (first->web) {
        return strcmp(first->name, second->name) == 0;
    }
    // A folder and a file in it count as the same target.
    return strcmp(first->name, second->name) == 0 || path_inside(first->name, second->name) ||
           path_inside(second->name, first->name);
}

// Runs the items of `list` as the nodes of a block, each edge making its later
// item wait for its earlier one. Frees `edges`.
static List *keyed_run(List *list, Closure *function, Adapter1 adapter, const TypeInfo *result,
                       int32_t (*edges)[2], int64_t edge_count, BlockProfile *profile) {
    int64_t count = list->length;
    NodeInfo *nodes = allocate_bytes((size_t)count * sizeof(NodeInfo));
    Successor *successors = allocate_bytes((size_t)edge_count * sizeof(Successor) + 1);
    for (int64_t node = 0; node < count; node++) {
        nodes[node] = (NodeInfo){keyed_item, 0, 0, NULL};
    }
    for (int64_t edge = 0; edge < edge_count; edge++) {
        nodes[edges[edge][0]].successor_count++;
        nodes[edges[edge][1]].predecessors++;
    }
    int64_t next = 0;
    for (int64_t node = 0; node < count; node++) {
        nodes[node].successors = successors + next;
        next += nodes[node].successor_count;
        nodes[node].successor_count = 0;
    }
    for (int64_t edge = 0; edge < edge_count; edge++) {
        NodeInfo *earlier = &nodes[edges[edge][0]];
        ((Successor *)earlier->successors)[earlier->successor_count++] =
            (Successor){edges[edge][1], (int32_t)edge};
    }
    free(edges);

    List *mapped = destrier_list_new(result, count);
    memset(mapped->data, 0, (size_t)(count * result->size));
    KeyedRun run = {function, adapter, retained_copies(list), list->element->size,
                    mapped->data, result->size};
    BlockInfo info = {(int32_t)count, (int32_t)edge_count, nodes, profile, (int32_t)count};
    destrier_run_block(&info, &run);
    free(run.arguments);
    free(nodes);
    free(successors);
    return mapped;
}

List *destrier_list_map_keyed(List *list, Closure *function, Adapter1 adapter,
                            const TypeInfo *result, const ItemKey *keys, int32_t key_count,
                            BlockProfile *profile) {
    int64_t count = list->length;
    if (count < 2 || count > INT32_MAX / 2) {
        return list_map_in_order(list, function, adapter, result, NULL);
    }
    // Two keys conflict only when one of them writes. When the compiler found
    // no target an item may write (reads of tables, files or URLs), no two
    // items can conflict: they all run at once, with no pairwise check.
    bool any_write = false;
    for (int32_t index = 0; index < key_count; index++) {
        any_write |= keys[index].write != 0;
    }
    if (!any_write) {
        return keyed_run(list, function, adapter, result, NULL, 0, profile);
    }
    // Each item's keys; an item's own text is its file or URL.
    ResolvedKey *resolved = allocate_bytes((size_t)(count * key_count) * sizeof(ResolvedKey) + 1);
    bool *writes = allocate_bytes((size_t)count);
    for (int64_t item = 0; item < count; item++) {
        writes[item] = false;
        for (int32_t index = 0; index < key_count; index++) {
            const ItemKey *key = &keys[index];
            ResolvedKey *slot = &resolved[item * key_count + index];
            slot->web = key->web != 0;
            slot->write = key->write != 0;
            writes[item] |= slot->write;
            const char *name = NULL;
            if (key->source == 0) {
                name = (*(String **)(list->data + item * list->element->size))->bytes;
            } else if (key->source == 1) {
                name = key->literal;
            }
            slot->name = name == NULL ? NULL : slot->web ? strdup(name) : normalized_path(name);
        }
    }
    // The edges: each item waits for the earlier items it conflicts with.
    int64_t edge_capacity = 16;
    int64_t edge_count = 0;
    int32_t(*edges)[2] = allocate_bytes((size_t)edge_capacity * sizeof(*edges));
    // Too many edges to keep: the items run in order.
    bool too_many = false;
    int64_t compared = 0;
    for (int64_t later = 1; later < count && !too_many; later++) {
        for (int64_t earlier = 0; earlier < later; earlier++) {
            if (!writes[later] && !writes[earlier]) {
                continue;
            }
            compared++;
            bool conflict = false;
            for (int32_t first = 0; first < key_count && !conflict; first++) {
                for (int32_t second = 0; second < key_count && !conflict; second++) {
                    conflict = keys_conflict(&resolved[later * key_count + first],
                                             &resolved[earlier * key_count + second]);
                }
            }
            if (!conflict) {
                continue;
            }
            if (edge_count == (int64_t)1 << 24) {
                too_many = true;
                break;
            }
            if (edge_count == edge_capacity) {
                edge_capacity *= 2;
                edges = realloc(edges, (size_t)edge_capacity * sizeof(*edges));
                if (edges == NULL) {
                    out_of_memory();
                }
            }
            edges[edge_count][0] = (int32_t)earlier;
            edges[edge_count][1] = (int32_t)later;
            edge_count++;
        }
    }
    if (statistics) {
        atomic_fetch_add(&item_pairs, compared);
    }
    for (int64_t index = 0; index < count * key_count; index++) {
        free(resolved[index].name);
    }
    free(resolved);
    free(writes);

    // Each item waiting for the one before it: nothing can overlap.
    bool chain = too_many || edge_count >= count - 1;
    if (chain && !too_many) {
        int64_t found = 0;
        for (int64_t edge = 0; edge < edge_count; edge++) {
            found += edges[edge][1] == edges[edge][0] + 1;
        }
        chain = found == count - 1;
    }
    if (chain) {
        free(edges);
        return list_map_in_order(list, function, adapter, result, NULL);
    }

    return keyed_run(list, function, adapter, result, edges, edge_count, profile);
}
typedef struct BatchIterator {
    Iterator iterator;
    Iterator *source;
    const TypeInfo *source_element;
    const TypeInfo *element;
    Closure *function;
    void *adapter;
    BlockProfile *profile;
    bool filter;
    bool exhausted;
    int64_t window;
    int64_t count;     // values in the current batch
    int64_t position;  // the next one to hand out
    char *items;       // filter: the source's values (owned until handed out)
    char *results;     // map: the results; filter: one bool per value
    char **panics;
} BatchIterator;

// Releases the values of the batch not handed out yet.
static void batch_release_rest(BatchIterator *batch) {
    for (int64_t index = batch->position; index < batch->count; index++) {
        if (batch->panics[index] != NULL) {
            free(batch->panics[index]);
            batch->panics[index] = NULL;
            if (!batch->filter) {
                continue;
            }
        }
        if (batch->filter) {
            if (batch->source_element->release != NULL) {
                batch->source_element->release(batch->items + index * batch->source_element->size);
            }
        } else if (batch->element->release != NULL) {
            batch->element->release(batch->results + index * batch->element->size);
        }
    }
    batch->position = batch->count;
}

static void batch_iterator_drop(Object *object) {
    BatchIterator *batch = (BatchIterator *)object;
    batch_release_rest(batch);
    free(batch->items);
    free(batch->results);
    free(batch->panics);
    destrier_release(batch->source);
    destrier_release(batch->function);
}

// Takes the next values from the source and runs the calls on them.
static bool batch_refill(BatchIterator *batch) {
    if (batch->exhausted) {
        return false;
    }
    int64_t size = batch->source_element->size;
    int64_t window = batch->window;
    batch->items = realloc(batch->items, (size_t)(window * size) + 1);
    if (batch->items == NULL) {
        out_of_memory();
    }
    int64_t count = 0;
    while (count < window && batch->source->next(batch->source, batch->items + count * size)) {
        count++;
    }
    if (count < window) {
        batch->exhausted = true;
    }
    if (batch->window < 1024) {
        batch->window *= 2;
    }
    if (count == 0) {
        return false;
    }
    int64_t result_size = batch->filter ? (int64_t)sizeof(bool) : batch->element->size;
    free(batch->results);
    batch->results = calloc((size_t)(count * result_size) + 1, 1);
    free(batch->panics);
    batch->panics = no_panics(count);
    if (batch->results == NULL) {
        out_of_memory();
    }
    // The predicate of a filter takes copies; the values stay here until
    // handed out.
    Batch job = {batch->function, batch->adapter, batch->items, size, batch->results,
                 result_size, count, 0, batch->panics,
                 batch->filter ? batch->source_element : NULL};
    run_batch(&job, batch->profile);
    batch->count = count;
    batch->position = 0;
    return true;
}

static bool batch_next(Iterator *iterator, void *out) {
    BatchIterator *batch = (BatchIterator *)iterator;
    for (;;) {
        if (batch->position == batch->count && !batch_refill(batch)) {
            return false;
        }
        int64_t index = batch->position++;
        if (batch->panics[index] != NULL) {
            char *message = batch->panics[index];
            batch->panics[index] = NULL;
            raise_panic(message);
        }
        if (!batch->filter) {
            memcpy(out, batch->results + index * batch->element->size,
                   (size_t)batch->element->size);
            return true;
        }
        char *item = batch->items + index * batch->source_element->size;
        if (((bool *)batch->results)[index]) {
            memcpy(out, item, (size_t)batch->source_element->size);
            return true;
        }
        if (batch->source_element->release != NULL) {
            batch->source_element->release(item);
        }
    }
}

static Iterator *batch_start(Generator *generator, bool filter) {
    ensure_pool();
    Mapped *mapped = (Mapped *)generator;
    BatchIterator *batch = destrier_allocate(sizeof(BatchIterator), batch_iterator_drop);
    batch->iterator.next = batch_next;
    batch->source = mapped->source->start(mapped->source);
    batch->source_element = mapped->source->element;
    batch->element = generator->element;
    destrier_retain(mapped->function);
    batch->function = mapped->function;
    batch->adapter = mapped->adapter;
    batch->profile = mapped->profile;
    batch->filter = filter;
    batch->exhausted = false;
    batch->window = thread_count * 2 > 2 ? thread_count * 2 : 2;
    batch->count = 0;
    batch->position = 0;
    batch->items = NULL;
    batch->results = NULL;
    batch->panics = NULL;
    return &batch->iterator;
}

// The script runs on a thread of its own with a large stack: while it waits
// for a block it may run other nodes on top of its own calls, and deep
// recursion should not depend on the size of the process's main stack.
static void (*script_function)(void);

// Running past the end of a thread's stack (deep recursion that is not a tail
// call) is a panic like any other: the handler runs on a small stack of its
// own, keeps what was already printed and stops the program. Nothing else in
// compiled code reads or writes memory it does not own, so any fault here is
// taken to be the stack running out.
#ifdef DESTRIER_WEB
// In a browser, running out of stack traps, which the page reports.
static void prepare_thread_stack(void) {}
static void catch_stack_overflow(void) {}
#elif defined(DESTRIER_WINDOWS)
// Windows raises an exception when a thread's stack runs out, and keeps a
// guard page's room for its handler.
static LONG CALLBACK crashed(EXCEPTION_POINTERS *exception);

// With DESTRIER_EXCEPTIONS set to a folder: the program's own addresses
// found on the stack (return addresses among them), as linked (image base
// 0x140000000), in <folder>/<pid>.txt, and a copy of the program beside it,
// for addr2line.
static void exception_trail(EXCEPTION_POINTERS *exception) {
    const char *folder = getenv("DESTRIER_EXCEPTIONS");
    if (folder == NULL || strlen(folder) < 2) {
        return;
    }
    char *base = (char *)GetModuleHandleA(NULL);
    IMAGE_NT_HEADERS *headers =
        (IMAGE_NT_HEADERS *)(base + ((IMAGE_DOS_HEADER *)base)->e_lfanew);
    uintptr_t low = (uintptr_t)base;
    uintptr_t high = low + headers->OptionalHeader.SizeOfImage;
    uintptr_t linked = 0x140000000u;
    char path[MAX_PATH + 64];
    snprintf(path, sizeof path, "%s\\%lu.txt", folder, (unsigned long)GetCurrentProcessId());
    FILE *trail = fopen(path, "a");
    if (trail == NULL) {
        return;
    }
    CONTEXT *context = exception->ContextRecord;
    fprintf(trail, "exception 0x%08lx\n0x%llx\n",
            (unsigned long)exception->ExceptionRecord->ExceptionCode,
            (unsigned long long)(context->Rip - low + linked));
    uintptr_t *slot = (uintptr_t *)context->Rsp;
    NT_TIB *tib = (NT_TIB *)NtCurrentTeb();
    uintptr_t *top = (uintptr_t *)tib->StackBase;
    for (int count = 0; slot < top && count < 200000; slot++, count++) {
        if (*slot >= low && *slot < high) {
            fprintf(trail, "0x%llx\n", (unsigned long long)(*slot - low + linked));
        }
    }
    fclose(trail);
    char program[MAX_PATH];
    if (GetModuleFileNameA(NULL, program, sizeof program) > 0) {
        snprintf(path, sizeof path, "%s\\%lu.exe", folder, (unsigned long)GetCurrentProcessId());
        CopyFileA(program, path, FALSE);
    }
}

static LONG CALLBACK stack_overflow(EXCEPTION_POINTERS *exception) {
    DWORD code = exception->ExceptionRecord->ExceptionCode;
    if (code != EXCEPTION_STACK_OVERFLOW) {
        // A fault in the program itself ends it here, before Windows walks
        // the stack to find a handler (a walk that can itself fail, with
        // 0xC00000FF, and then nothing says where it was). Faults in other
        // modules are left to them: some catch their own.
        HMODULE module = NULL;
        bool fatal = code == EXCEPTION_ACCESS_VIOLATION ||
                     code == EXCEPTION_ILLEGAL_INSTRUCTION ||
                     code == EXCEPTION_INT_DIVIDE_BY_ZERO ||
                     code == EXCEPTION_PRIV_INSTRUCTION || code == EXCEPTION_IN_PAGE_ERROR;
        if (fatal &&
            GetModuleHandleExA(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS |
                                   GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                               (LPCSTR)exception->ExceptionRecord->ExceptionAddress,
                               &module) &&
            module == GetModuleHandleA(NULL)) {
            crashed(exception);
            TerminateProcess(GetCurrentProcess(), (UINT)code);
        }
        if (getenv("DESTRIER_EXCEPTIONS") != NULL) {
            // Every exception, even one another module handles: where a
            // program stops without a word.
            crashed(exception);
            exception_trail(exception);
        }
        return EXCEPTION_CONTINUE_SEARCH;
    }
    fflush(stdout);
    static const char message[] = "panic: stack overflow\n";
    int written = _write(2, message, sizeof message - 1);
    (void)written;
    _exit(101);
}

// Room kept at the end of each thread's stack for the handler.
static void prepare_thread_stack(void) {
    ULONG room = 64 * 1024;
    SetThreadStackGuarantee(&room);
}

// Any other fault ends the program with its exception code (`dst run`
// reports it); first it says where, by module and offset, as Windows keeps
// no core files to look at.
static LONG CALLBACK crashed(EXCEPTION_POINTERS *exception) {
    void *address = exception->ExceptionRecord->ExceptionAddress;
    HMODULE module = NULL;
    char name[MAX_PATH] = "?";
    if (GetModuleHandleExA(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS |
                               GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                           (LPCSTR)address, &module) &&
        GetModuleFileNameA(module, name, sizeof name) == 0) {
        strcpy(name, "?");
    }
    const char *file = strrchr(name, '\\');
    fflush(stdout);
    fprintf(stderr, "panic: crashed (exception 0x%08lx in %s+0x%llx)\n",
            (unsigned long)exception->ExceptionRecord->ExceptionCode,
            file != NULL ? file + 1 : name,
            (unsigned long long)((char *)address - (char *)module));
    fflush(stderr);
    return EXCEPTION_CONTINUE_SEARCH;
}

static void catch_stack_overflow(void) {
    SetUnhandledExceptionFilter(crashed);
    AddVectoredExceptionHandler(1, stack_overflow);
}
#else
static void stack_overflow(int signal) {
    (void)signal;
    fflush(stdout);
    static const char message[] = "panic: stack overflow\n";
    ssize_t written = write(STDERR_FILENO, message, sizeof message - 1);
    (void)written;
    _exit(101);
}

static void prepare_thread_stack(void) {
    stack_t alternate;
    alternate.ss_size = 64 * 1024;
    alternate.ss_sp = malloc(alternate.ss_size);
    alternate.ss_flags = 0;
    if (alternate.ss_sp != NULL) {
        sigaltstack(&alternate, NULL);
    }
}

static void catch_stack_overflow(void) {
    struct sigaction action;
    memset(&action, 0, sizeof action);
    action.sa_handler = stack_overflow;
    action.sa_flags = SA_ONSTACK;
    sigemptyset(&action.sa_mask);
    sigaction(SIGSEGV, &action, NULL);
    sigaction(SIGBUS, &action, NULL);
}
#endif
