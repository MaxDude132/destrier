# Benchmarks

Small Destrier programs that exercise the parallel runtime, and a script that
builds and times them:

```sh
cargo build --release
python3 benchmarks/run.py                 # every benchmark, 1 thread and all cores
python3 benchmarks/run.py --runs 10 --threads 1,2,4 small_tasks
```

To see where a benchmark spends its time, build it and run it under perf
(see [docs/tools/profiling.md](../docs/tools/profiling.md)):
`dst build benchmarks/effects.dst && perf record -g ./effects && perf report`.

| Benchmark | What it stresses |
| --- | --- |
| `fan_out` | independent slow calls, a parallel `map`, a loop whose pure line runs ahead |
| `small_tasks` | a recursion with two independent calls per level (4 million blocks), a short function called 2 million times |
| `effects` | 20,000 ordered prints with pure work around them, two files written on their own targets |
| `reference_counts` | short-lived strings, objects and lists, `with` copies, a map rebuilt key by key |
| `library_json` | `to_json` and `parse` / `parse<T>` on 40,000 objects |
| `short_lived` | small objects and local functions that never leave the function making them (stack objects, spec item 116) |
| `split_calls` | recursions written as one statement (`f(n - 1) + f(n - 2)`), whose calls the compiler splits |
| `map_big_unshared` | a 20,000-key map nothing else holds, updated 500,000 times in place, then read |
| `map_big_shared` | the same map keeping the version before each update alive, so each `with` copies its path |
| `map_small_unshared` | 200,000 maps of 12 string keys built one key at a time |
| `map_small_shared` | a 12-key map changed 200,000 times while it stays in use |
| `map_literal_keys` | lookups by literal long keys in a map built from computed text (interned keys, spec item 118) |
| `map_class_keys` | a 20,000-key map whose keys are a class with `equals` and `compare`, updated 500,000 times, then read (spec item 162) |
| `map_loop` | a `for` over a 300,000-entry map, ten times (the loop walks the tree, spec item 162) |

`run.py` prints the median wall time, the median CPU time and the peak
memory of each, and stops if a program's output changes between runs.

## Regression guard

`regression.py` compares two compilers on every benchmark here and in
`versus_python/` (the Destrier side only). CI runs it after each push to main
against the commit before; see "Benchmark guard on main" in
docs/contributing/tests.md.

```sh
python3 benchmarks/regression.py --before old/dst --after target/release/dst
python3 benchmarks/regression.py --before old/dst --after new/dst --runs 20 json_data maps
```

It builds each benchmark with both, runs the two programs in turn (`--runs`
times each, 10 by default, on 1 thread and on all cores), and compares median
wall times. A benchmark more than `--tolerance` (0.15) and `--min-delta`
(0.005 s) slower is timed again with twice the runs, and fails only if it is
still slower. Comparing main with itself on a 4-core cloud container, single
medians moved by up to 18% and the retry cleared them; comparing main with
the build from before PR 72 flagged `json_data`, `library_json` and `strings`.

## Results

4-core cloud container, median of 3 to 5 runs, seconds of wall time. "Before"
is main at 1a6a498, "after" this folder's commit.

| Benchmark | 1 thread before | 1 thread after | 4 threads before | 4 threads after |
| --- | ---: | ---: | ---: | ---: |
| `fan_out` | 0.093 | 0.086 | 0.035 | 0.028 |
| `small_tasks` | 0.445 | 0.181 | 0.834 | 0.139 |
| `effects` | 0.404 | 0.338 | 0.141 | 0.119 |
| `reference_counts` | 0.539 | 0.581 | 0.675 | 0.246 |
| `library_json` | 5.490 | 4.228 | 193.8 | 3.665 |

Timings vary by about 10% from run to run on this machine.

### In-place appends

After `List.append` started reusing a list nothing else holds (item 76 of
docs/spec-questions.md), `library_json` went from 4.23 to 3.43 s on one
thread and from 3.67 to 3.17 s on four; the other benchmarks did not change
beyond noise.

### Many small tasks (item 111)

Every block read its profile to choose between the pool and running in
order, and every thread wrote it back each time it timed a run, so a
recursion made that cache line bounce between cores. Profiles are now
written only when a decision changes, in-order blocks are timed one run in
256, and `map` batches are measured by the work of their calls. Same
machine, median of 9, `main` (6f6bca2) against this change:

| Benchmark | 4 threads before | after | CPU before | after |
| --- | ---: | ---: | ---: | ---: |
| `small_tasks` | 0.089 | 0.067 | 0.210 | 0.130 |
| `tree(24)` alone | 0.147 | 0.087 | 0.563 | 0.327 |

The other benchmarks here and in `versus_python/` did not change beyond
noise, on one thread or four.

## Web server

`server/app.dst` is an app with one route per kind of load, and
`server/run.py` builds it, starts it and puts load on it with
`server/load.c`, a small epoll client (Linux only) built with `cc`:

```sh
cargo build --release
python3 benchmarks/server/run.py                  # every scenario, 5 s each, median of 3
python3 benchmarks/server/run.py --seconds 10 database json
```

| Scenario | What it stresses |
| --- | --- |
| `json` | `GET /json`: a small object as JSON, 64 keep-alive connections |
| `database` | `GET /items/{id}`: one SQLite row by key, ids 1 to 1000 in turn, 64 connections |
| `connections` | `GET /json` on 1,000 keep-alive connections |
| `websocket` | a websocket echoing 32-character messages, 64 sockets |
| `idle` | `GET /json` on 64 connections while 10,000 more stay open and send nothing; prints the app's threads and memory |
| `body_text` | `POST /echo`: a 1 MB text body, sent back, 16 connections |
| `body_json` | `POST /upload`: a 1 MB JSON body read into a class, 16 connections |

The client runs on half the cores (`LOAD_THREADS` to change it) and the app
on the others, so the numbers are what one machine serves itself, not what
the server could do alone. Each connection sends its next request as soon as
the last answer is in. The last column is the app's CPU time per request
(from /proc), which does not depend on how the app and the client share the
cores.

### Results

4-core cloud container, 5 s per scenario, median of 3 runs. Requests (or
websocket messages) per second, and latency in milliseconds. "Before" is the
server module as first merged (88283d7), "after" this folder's commit.

| Scenario | Per second before | after | p50 before | after | p99 before | after | max before | after |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `json` | 34,093 | 97,509 | 1.44 | 0.56 | 8.74 | 3.78 | 24 | 21 |
| `database` | 23,515 | 68,604 | 0.34 | 0.73 | 35.88 | 5.02 | 431 | 23 |
| `connections` | 25,205 | 82,301 | 27.3 | 11.4 | 96.6 | 23.6 | 1,102 | 112 |
| `websocket` | 57,622 | 130,960 | 0.86 | 0.42 | 5.74 | 2.00 | 21 | 9 |
| `body_text` | 277 | 1,049 | 55.7 | 13.5 | 98.8 | 37.1 | 191 | 108 |
| `body_json` | 3 | 78 | 5,671 | 196 | 7,291 | 359 | 7,291 | 405 |

(`body_json` before: one 30-second run, since no request finished within 5
seconds.)

What made the difference, in order of effect (item 86 of
docs/spec-questions.md):

- **Live-object counting.** A connection's thread is outside the thread
  pool, and every such thread counted allocations in the same slot, with an
  atomic add: one cache line written by every connection on every
  allocation. It now counts in a thread-local, added to the total when the
  thread ends. This alone roughly tripled `json`.
- **Read-only transactions.** Every handler is atomic, and on SQLite an
  atomic block began `BEGIN IMMEDIATE`, which takes the write lock: reads
  ran one at a time, and those that found the lock taken slept in SQLite's
  busy handler (up to 100 ms a try, hence the 431 ms worst case). A block
  the compiler sees cannot write the database now begins a plain `BEGIN`
  and reads a snapshot alongside the others. Blocks that may write wait for
  each other inside the program and are woken as soon as the one before
  ends.
- **JSON strings.** `parse` built each string one character at a time, by
  appending to a list it could not reuse (the statement ran as a task, which
  borrows its inputs), so each string cost the square of its length; it
  now adds each run of plain characters at once. `characters()` also stopped
  allocating a string per ASCII character. `parse<T>` of the 1 MB body went
  from 0.84 s to 0.05 s, and `library_json` above from 2.76 to 1.65 s on one
  thread (peak memory 279 to 97 MB).
- **Large bodies.** The request reached Destrier as length-prefixed fields that
  a Destrier function split by slicing the rest of the text once per field,
  counting characters each time; the runtime now splits it in one pass
  (`server_fields`), and counting characters reads 8 bytes at a time.
- **Smaller things.** The request log line is one `write` instead of a
  `fprintf` that locks `stderr`; `stdout` is flushed after a request only
  when the handler printed; a keep-alive connection reads the next request
  without a `poll` first when it has already arrived.

Not changed then: each connection still had a thread of its own (see
"An event loop" below).

### Reading JSON bodies faster (item 106)

`parse<T>` of the 1 MB body still called a Destrier function for each
character to find where white space, plain text and numbers end, and sliced
the list of characters before joining each run. Those loops are now one
native pass each (`run_end`, `run_text`, compiler functions private to the
`json` module), and `characters()` makes its list once at its size.
Same machine, `main` (d32d905) against this change, median of 3 runs of 5 s:

| Scenario | Per second before | after | p50 before | after | p99 before | after |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `body_json` | 77 | 181 | 199.8 | 85.7 | 318.8 | 118.4 |

`parse<T>` of the body alone went from 44 to 13 ms on one thread. The other
scenarios did not change beyond run-to-run noise (`body_text` moves between
about 850 and 1,500 from one run to the next on this container).

### An event loop (item 112)

Connections now wait in epoll (kqueue on macOS) instead of holding a thread
each; a request is answered on one of a thread per core, and a handler that
waits gets a thread standing in for it. Same machine, `main` (f2c8dd2)
against this change, one run of the whole table each (median of 3 runs of
5 s per scenario); "cpu" is the app's CPU time per request in microseconds:

| Scenario | Per second before | after | p99 ms before | after | cpu before | after |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `json` | 99,075 | 127,974 | 3.45 | 4.43 | 28.6 | 18.6 |
| `database` | 62,072 | 70,180 | 5.38 | 5.41 | 49.7 | 33.0 |
| `connections` | 90,445 | 132,923 | 23.55 | 12.75 | 31.6 | 17.1 |
| `websocket` | 118,042 | 157,624 | 2.83 | 4.32 | 23.1 | 15.1 |
| `idle` | 95,298 | 133,043 | 3.65 | 4.45 | 29.8 | 17.7 |
| `body_text` | 859 | 1,054 | 42.2 | 28.9 | 3,923 | 2,254 |
| `body_json` | 360 | 355 | 79.8 | 63.3 | 9,689 | 7,465 |

With the 10,000 quiet connections of `idle` open, the app had 10,005 threads
and 199 MB resident before, 9 threads and 8 MB after. The 1 MB bodies come
in at the same rate for less CPU: with 4 threads instead of 16 the app takes
a smaller share of the 4 cores it shares with the load client. The p99 of
the small requests is a little higher: an answer now and then waits for a
thread that is answering another connection.

## Pages rendered per request

`pages/` is a small portfolio site like the one a Django site was ported to:
a server on Postgres with a JSON call (`/api/home`) and a page with routes
(`web/site.dst`) that the server renders for each request. `pages/run.py`
builds it, seeds the database and runs `wrk` at 1, 10 and 50 connections on
four pages and the JSON call, with memory idle, at its peak under 50
connections (the server and the renderers it started) and after the load:

```sh
cargo build --release
python3 benchmarks/pages/run.py                       # needs wrk and Postgres (BENCH_DATABASE)
python3 benchmarks/pages/run.py --dst old/dst --dst target/release/dst   # compare, same run
```

Renderers kept running (spec item 154), main 1520d06 against the change, same
run, 4 cores shared with wrk and Postgres 16, 8 seconds per level:

| Page | Conn. | before req/s | before p50 / p90 / p99 | after req/s | after p50 / p90 / p99 |
| --- | --- | --- | --- | --- | --- |
| /en/ | 1 | 136 | 7.29 / 7.88 / 9.53 ms | 992 | 0.99 / 1.14 / 1.64 ms |
|  | 10 | 532 | 18.4 / 25.8 / 32.8 ms | 2,942 | 3.31 / 5.50 / 8.58 ms |
|  | 50 | 567 | 86 / 124 / 175 ms | 2,482 | 19.7 / 38.3 / 62.1 ms |
| /en/projects/ | 1 | 133 | 7.44 / 7.94 / 9.45 ms | 1,169 | 0.83 / 0.97 / 1.52 ms |
|  | 10 | 548 | 17.8 / 24.9 / 32.4 ms | 3,296 | 2.98 / 4.77 / 7.14 ms |
|  | 50 | 623 | 80 / 110 / 141 ms | 3,128 | 15.9 / 30.3 / 45.4 ms |
| /en/blog/ | 1 | 137 | 7.23 / 7.88 / 9.70 ms | 1,016 | 0.96 / 1.14 / 1.74 ms |
|  | 10 | 515 | 19.0 / 27.0 / 34.0 ms | 2,812 | 3.44 / 5.67 / 8.82 ms |
|  | 50 | 580 | 86 / 120 / 161 ms | 2,898 | 17.1 / 32.7 / 49.1 ms |
| /en/blog/first-post/ | 1 | 147 | 6.66 / 7.42 / 9.61 ms | 961 | 0.99 / 1.27 / 1.88 ms |
|  | 10 | 560 | 17.6 / 24.2 / 32.2 ms | 2,460 | 3.91 / 6.68 / 10.5 ms |
|  | 50 | 602 | 81 / 119 / 151 ms | 2,469 | 20.6 / 38.8 / 60.6 ms |
| /api/home | 1 | 2,030 | 0.48 / 0.54 / 0.74 ms | 2,058 | 0.47 / 0.54 / 0.77 ms |
|  | 10 | 8,295 | 1.14 / 1.92 / 2.84 ms | 8,368 | 1.15 / 1.86 / 2.60 ms |
|  | 50 | 7,880 | 5.5 / 12.0 / 40.8 ms | 7,717 | 5.7 / 11.5 / 40.4 ms |

| | before | after |
| --- | --- | --- |
| Memory idle | 5.2 MB | 5.5 MB |
| Peak memory under 50 connections (server + renderers) | 480 MB | 92 MB |
| Memory right after the load (renderers stop after a minute idle) | 50 MB | 95 MB |
| Build from an empty cache | 11.1 s | 11.1 s |

The pages are the same bytes. Memory is resident memory summed over the
processes: each renderer is about 13 MB resident but 5 MB of its own
(proportional set size), the rest being shared libraries.

## Database calls

`python3 benchmarks/database/run.py [--rows N] [--lookups N] [--runs N] [kinds]` times the table functions of `benchmarks/database/database.dst` (accounts with 5 purchases each) on SQLite in memory, a SQLite file, and the servers named by `DESTRIER_POSTGRES_URL`, `DESTRIER_MYSQL_URL` and `DESTRIER_MARIADB_URL` (emptied first). Indexes are those derived from the queries (item 158); `email_copy` is read only by raw SQL, so it has none, to show what an index saves.

Microseconds per call, median of 3 runs, 20000 accounts, 2000 lookups, on the 4-core cloud machine (2026-12-17, Postgres 16 and MariaDB 10.11 on the same machine):

| step | memory | sqlite | postgres | mariadb |
| --- | --: | --: | --: | --: |
| insert (account + 5 purchases) | 29.6 | 27.8 | 495.8 | 288.2 |
| get by id | 3.9 | 4.3 | 75.2 | 51.3 |
| filter on an indexed column | 4.2 | 4.7 | 74.0 | 61.4 |
| same filter, no index (raw SQL) | 450.6 | 443.9 | 923.3 | 3565.1 |
| filter + order_by + limit 20 | 19.3 | 21.0 | 97.9 | 93.5 |
| rows of a reference (5 each) | 8.0 | 9.0 | 72.5 | 64.9 |
| 500 rows + their references, batched | 1770 | 1788 | 3068 | 2257 |
| 500 rows + a lookup per row (rewritten) | 2981 | 3048 | 4421 | 3741 |

### N+1 (item 161)

The last line, a helper calling `Account.get(Account.id == purchase.account_id)` for each of 500 rows, ran 501 queries before item 161: 2001, 2260, 39338 and 23913 µs. It now runs 2 (the rows, then every account they name with one `IN`): 9 times faster on Postgres, 6 on MariaDB. On SQLite, where a query costs about 4 µs, the bookkeeping per row (finding the row's part of the shared result) makes it 1.35 to 1.5 times slower than the 501 tiny queries were; a reference read (`purchase.account!`, the line above) costs no more than before. A first version wrote the `IN` as `COALESCE(id IN (...), FALSE)`, which no database serves with an index (4800 µs on SQLite); the rewritten query now writes a plain `IN`.

## Build settings: optimization level, LTO, PGO

How programs are built was measured on the benchmarks above and those in
`versus_python/` (4-core container, median of 3 to 5 runs, each setting
built and run side by side; single-function benchmarks such as `recursion`
move by up to 10% from code layout alone). Ratios are against today's
build, LLVM `default<O2>` for the program and `cc -O2` (gcc 13) for the
runtime; below 1 is faster.

| Setting | Geometric mean | Best | Worst |
| --- | ---: | --- | --- |
| `-O3` for both (and `dst build` 1.3x slower) | 1.01 | `strings` 0.90 | `maps` 1.27 |
| runtime with clang instead of gcc | 1.01 to 1.02 | `loops` 0.95 | `parallel` 1.15 |
| LTO (program bitcode + runtime, `clang -flto` and lld) | 0.94 to 0.99 | `loops` 0.54, `small_tasks` 0.68 | `lists` 1.31, `recursion` 1.28, `parallel` 1.13 |
| LTO, LLVM's `lto<O2>` in `dst` itself (no lld) | 1.01 to 1.06 | `loops` 0.90 | `parallel` 1.33 |
| PGO of the runtime (clang, trained on `benchmarks/` and `tests/cases/run`) | 0.96 | `loops` 0.82 | `parallel` 1.04 |
| PGO + LTO | 0.92 | `loops` 0.41 | `lists` 1.16, `parallel` 1.14 |

Nothing here is adopted: `-O3` gains nothing and builds slower, and the
LTO and PGO gains need clang and lld on the machine that runs `dst` (or a
runtime shipped as LLVM bitcode with a profile tied to one LLVM version),
for a few percent overall and losses on the scheduler-bound benchmarks.
The one large gain is in `loops`: with LTO the runtime's integer helpers
(`destrier_int_remainder`, 37% of its time, and `destrier_int_compare`) are
inlined into the program. Inlining those fast paths in the generated code
gets that without LTO.

What changed instead is the build time. Compiling the runtime took 1.6 of
the 1.7 seconds of `dst build` for a small program, and it is the same
for most programs, so `dst` now keeps the compiled runtime in a cache
folder (`DESTRIER_CACHE`, see `docs/tools/commands.md`), named after its
source, flags and the C compiler's version. The runtime is compiled with
the same compiler and flags as before, so programs run as before.

| `dst build` | Before | First build | Next builds |
| --- | ---: | ---: | ---: |
| `loops` | 1.69 s | 1.76 s | 0.05 s |
| `json_data` | 1.91 s | 1.95 s | 0.31 s |
| `sqlite` (runtime with its SQL part, SQLite linked) | 2.67 s | 2.72 s | 0.43 s |

`dst run` gains the same, and the test suite went from 4 min 43 s to
3 min 39 s once the cache was warm.
