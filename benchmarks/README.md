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
| `map_class_keys` | a 20,000-key map whose keys are a class with `equals` and `compare`, updated 500,000 times, then read (spec item 163) |
| `map_loop` | a `for` over a 300,000-entry map, ten times (the loop walks the tree, spec item 163) |
| `map_prefix_keys` | 3 million lookups in a 200,000-key map whose keys share a long start (`/api/v2/customers/{n}/orders`), by equal text built apart (spec item 171) |
| `list_loops` | `fold`, `map` and `filter` over 1,000 objects with local functions, 20,000 times (spec item 290) |
| `ui_frames` | a 300-row `ui` app drawn as a window and as a page while it is clicked and scrolled (spec item 289) |

`run.py` prints the median wall time, the median CPU time and the peak
memory of each, and stops if a program's output changes between runs.

## Rerun on 17 December

Every suite in this folder was run again on main at 65bad59 (after PR 153)
and, where the programs exist on both, on main of 15 December at d462c23
(the version the earlier tables and the performance deck were made from),
built and run on the same 4-core cloud container (Intel Xeon 2.1 GHz). This
host is slower than the one of 15 December (Python takes about 1.4 times as
long), so compare the two columns of a table, not these numbers with older
tables. Wall seconds, median of 5 runs:

| Benchmark | 1 thread, 15 Dec | 1 thread, now | 4 threads, 15 Dec | 4 threads, now |
| --- | ---: | ---: | ---: | ---: |
| `effects` | 0.425 | 0.415 | 0.141 | 0.128 |
| `fan_out` | 0.110 | 0.105 | 0.035 | 0.034 |
| `library_json` | 0.379 | 0.387 | 0.356 | 0.346 |
| `map_big_shared` | 0.962 | 0.944 | 0.943 | 0.993 |
| `map_big_unshared` | 0.329 | 0.243 | 0.316 | 0.246 |
| `map_class_keys` | (not possible) | 0.259 | | 0.264 |
| `map_literal_keys` | 0.739 | 0.792 | 0.717 | 0.790 |
| `map_loop` | (not possible) | 0.309 | | 0.305 |
| `map_small_shared` | 0.114 | 0.117 | 0.116 | 0.120 |
| `map_small_unshared` | 0.332 | 0.344 | 0.340 | 0.357 |
| `reference_counts` | 0.231 | 0.221 | 0.123 | 0.138 |
| `short_lived` | 0.121 | 0.118 | 0.517 | 0.533 |
| `small_tasks` | 0.181 | 0.173 | 0.108 | 0.108 |
| `split_calls` | 0.304 | 0.296 | 0.168 | 0.187 |

Differences above 5% were timed again with the two programs run in turn (11
to 15 runs each):

- `map_big_unshared` is 26% faster (PR 153).
- `map_literal_keys` is 9% slower than on 15 December, and 13% slower than
  main just before PR 150 (bfc8b93): most likely PR 153's smaller map nodes,
  not bisected.
- `short_lived` on 4 threads takes 4.4 times as long as on 1 thread, on
  both versions: not a regression, but a case the pool makes worse.
- The others, including `recursion` and `parallel` in `versus_python/`
  (which a first pass showed 40 to 50% slower), are within run-to-run noise
  when run in turn.

The web server, the rendered pages and the database calls are below, each
under its own heading.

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
| `store` | `GET /visit`: a counter in a [store](../docs/library/stores.md) shared by every request, changed atomically, 64 connections |
| `references` | `GET /sales/{day}`: 20 SQLite rows and the row each one references (read together in one query, item 161), 64 connections |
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

### Rerun on 17 December

Same machine, main 65bad59 against main of 15 December (d462c23); median of
3 runs of 5 s. `store` and `references` are new.

| Scenario | 15 Dec per s | now per s | 15 Dec cpu µs | now cpu µs |
| --- | ---: | ---: | ---: | ---: |
| `json` | 139,549 | 119,793 | 16.9 | 19.0 |
| `database` | 90,331 | 82,461 | 25.2 | 27.4 |
| `store` | | 69,190 | | |
| `references` | | 18,918 | | |
| `connections` | 123,294 | 113,557 | 18.1 | |
| `websocket` | 161,261 | 158,520 | 14.6 | |
| `idle` | 124,867 | 101,866 | 18.6 | |
| `body_text` | 1,297 | 1,792 | 1,897 | |
| `body_json` | 422 | 501 | 6,289 | |

(`json` and `database`: the third of three alternating runs of the two
apps; the others from one full run each.) Large bodies got faster (bodies
are bytes now, PR 136). Small requests got about 13% slower per request:
bisecting with a `GET /json` app over the merges since 15 December gives
136k requests per second up to PR 135, 120k after PR 137 (the `log` module:
request lines go through a `Logger`), 107k after PR 134 (background jobs),
then back to 121k after PR 147 (job runners start one at a time). The log
line and the job runner are the two places to look.

`store` answers 40% fewer requests than `json`: every request changes the
same key, so they wait for each other. `references` reads 20 rows and the
20 rows they reference in 2 queries.

### Database rows, stores and JSON bodies (item 185)

The app on cores 0-1 and the load on 2-3 (`taskset`), median of 5 runs of
3 s; "cpu" is the app's CPU time per request in microseconds. Main 382b15c
against this change, and the axum app of `versus_python/rust`:

| Scenario | main per s | now per s | axum per s | main cpu | now cpu | axum cpu |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `json` | 151,408 | 164,949 | 218,686 | 12.6 | 11.9 | 8.5 |
| `database` | 96,729 | 99,273 | 135,011 | 19.8 | 19.2 | 13.2 |
| `store` | 127,999 | 130,236 | 209,874 | 14.7 | 14.8 | 8.8 |
| `body_json` | 874 | 1,971 | 1,685 | 2,236 | 950 | 1,159 |

`parse<T>` now builds the class straight from the text (no `Json` value in
between), which was 70% of `body_json`. The small requests gained little:
the kernel's share is the same as axum's, but the app's user CPU is about
twice axum's on every request (the request crosses into Destrier as
length-prefixed text, is read into maps, and the answer goes back as
text), which is where the rest of the gap is.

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

### Rerun on 17 December

Same machine, main 65bad59 against main just before PR 149 (b004110) and
PR 149 itself (bfc8b93), 5 s per level, run in turn; requests per second:

| Page | Conn. | before PR 149 | PR 149 | now |
| --- | --- | ---: | ---: | ---: |
| /en/ | 1 | 809 | 725 | 691 |
|  | 10 | 2,120 | 1,738 | 1,682 |
|  | 50 | 1,925 | 1,600 | 1,538 |
| /en/projects/ | 10 | 2,187 | 2,030 | 1,962 |
| /en/blog/ | 10 | 2,169 | 1,875 | 1,827 |
| /en/blog/first-post/ | 10 | 2,230 | 2,110 | 2,085 |
| /api/home | 10 | 6,980 | 6,914 | 6,755 |

Rendered pages lost 10 to 20% with PR 149 (children of elements as blocks,
spec item 158); the JSON call they make did not change. Peak memory under
50 connections is the same (92 MB); "now" is the mean of three runs, the others of two and one, and a build from an empty cache takes
20 s.

## Database calls

`python3 benchmarks/database/run.py [--rows N] [--small-rows N] [--lookups N] [--vectors N] [--searches N] [--runs N] [kinds]` runs the programs of `benchmarks/database/` on SQLite in memory, a SQLite file, and the servers named by `DESTRIER_POSTGRES_URL`, `DESTRIER_MYSQL_URL`, `DESTRIER_MARIADB_URL`, `DESTRIER_MARIADB_VECTOR_URL` (MariaDB 11.7 or newer, for vectors), `DESTRIER_REDIS_URL` and `DESTRIER_MONGO_URL` (emptied first):

- `database.dst`: the table functions (accounts with 5 purchases each), with no raw SQL so that the same program runs on every backend. Indexes are those derived from the queries (item 158).
- `unindexed.dst`: the same lookup on a column read only by raw SQL, so it has no index, to show what an index saves (SQL backends).
- `vectors.dst`: the 10 nearest of 10,000 `Vector(64)` rows by cosine distance, without and with `(index)`; the first indexed search is timed on its own, since on SQLite, Redis and MongoDB it builds the program's index (item 179).
- `keys.dst` (Redis): a store in memory against a store kept in Redis, and declared keys.

Microseconds per call, median of 3 runs, 20,000 accounts (2,000 on Redis and MongoDB, see below), 2,000 lookups, on the 4-core cloud machine (2026-12-17, main 65bad59, Postgres 16 with pgvector 0.6, MariaDB 10.11 and 11.8, Redis 7, MongoDB 7 as a one-member replica set, all on the same machine):

| step | memory | sqlite | postgres | mariadb | mariadb 11.8 | redis | mongo |
| --- | --: | --: | --: | --: | --: | --: | --: |
| insert (account + 5 purchases) | 46.7 | 43.6 | 720.8 | 336.6 | | 3418.2 | 7741.3 |
| get by id | 5.1 | 6.8 | 95.2 | 62.6 | | 48.1 | 254.1 |
| filter on an indexed column | 5.9 | 7.6 | 96.3 | 76.8 | | 84.2 | 1136.9 |
| same filter, no index (raw SQL) | 647.9 | 654.4 | 1487.8 | 5958.3 | | | |
| filter + order_by + limit 20 | 26.4 | 29.5 | 135.0 | 133.7 | | 247.4 | 1277.7 |
| rows of a reference (5 each) | 11.2 | 14.2 | 107.0 | 85.4 | | 107.3 | 3983.2 |
| 500 rows + their references, batched | 2729 | 2668 | 4842 | 3782 | | 17202 | 21738 |
| 500 rows + a lookup per row (rewritten) | 5292 | 4822 | 7279 | 5837 | | 20145 | 24079 |
| insert 2 rows with a vector of 64 | 186.1 | 175.1 | 918.7 | | 674.3 | 3191.0 | 3063.7 |
| 10 nearest, no index | 162013 | 158185 | 3198 | | 4191 | 272420 | 634595 |
| 10 nearest, `(index)` | 162427 | 156115 | 666 | | 882 | 276672 | 633880 |

| Redis (`keys.dst`) | µs per call |
| --- | --: |
| store in memory: `change` | 0.5 |
| store on Redis: `change` | 69.2 |
| counter key: `add` | 32.0 |
| value key: `put` + `get` (JSON) | 69.6 |
| list key: `push`, then `pop` | 34.6 |

What this shows, beyond the SQL numbers of item 161 below (this host is slower; the ratios between backends hold):

- **Redis bulk inserts slow down as an atomic block grows.** The block keeps one transaction that watches every key it read, and each `WATCH` costs more as the list grows: per account and its 5 purchases, 2.2 ms at 1,000 accounts, 3.6 ms at 2,000, 7.9 ms at 4,000; 20,000 had not finished after 3 minutes. Hence `--small-rows`.
- **MongoDB aborts the 20,000-account fill** (`Transaction ... has been aborted`, error 251): 100,000 inserts in one transaction outlive the server's 60-second transaction limit. At 2,000 accounts it works.
- **MongoDB has no derived indexes yet.** Only `_id` is indexed (checked with `getIndexes()`), so a filter on `email` scans the collection: 1,137 µs against 254 µs by id at 2,000 accounts, and 7,900 µs at 22,000. Derived indexes (item 158) cover the SQL backends and Redis.
- **Vector search without a server index was slow.** SQLite, Redis and MongoDB measured every row: 158 ms per search over 10,000 vectors on SQLite, where Postgres takes 3.2 ms without its index and 0.67 ms with HNSW. MariaDB 11.8's vector index cuts 4.2 ms to 0.88 ms. Item 173 makes `(index)` work on SQLite, Redis and MongoDB with an HNSW graph the program keeps; see the table below.

- **A store kept in Redis costs a round trip** (69 µs for `change`) against 0.5 µs in memory.

### Vector indexes kept by the program (item 179)

`vectors.dst`, µs per call, median of 3 runs, 4 threads, 10,000 `Vector(64)` rows (2026-12-18, Postgres 16 with pgvector 0.8, Redis 7, MongoDB 7 one-member replica set, same machine):

| step | memory | sqlite | postgres | redis | mongo |
| --- | --: | --: | --: | --: | --: |
| insert 2 rows with a vector of 64 | 154.5 | 166.5 | 868.2 | 432.5 | 382.5 |
| 10 nearest, no index | 17511 | 18651 | 2618 | 52299 | 153507 |
| first search with `(index)` (builds the graph) | 1056521 | 979376 | 881 | 1025664 | 873062 |
| 10 nearest, `(index)` | 502 | 450 | 549 | 663 | 3715 |

The graph proposes the 40 nearest candidates (twice limit + skip when more), and the database measures those exactly, so results are the exact distances; recall@10 against exact search was 0.999 at 50,000 random vectors. The first search builds the graph, about a second per 10,000 vectors; changes made by other programs are followed (SQLite triggers into `dst_vector_changes`, a Redis stream, a MongoDB change stream). On MongoDB most of what is left is reading the 40 candidate vectors back as text.

**Built at launch (item 180, 2026-12-19).** The graph is now built in the background when the program opens the database at start-up, rather than inside the first search; searches made before it is ready measure every row. The table above was measured before that change. A program restarted on 10,000 `Vector(64)` rows already there, searching for the 3 nearest at once, after 1.5 s, then again (ms, one run, same machine as above; the build itself takes about 0.77 s of one core):

| | first search, at launch | second | after 1.5 s |
| --- | --: | --: | --: |
| SQLite, before | 770 | 0.5 | 0.9 |
| SQLite, now | 18 | 13 | 0.9 |
| Redis, before | 770 | 1.1 | 0.8 |
| Redis, now | 49 | 45 | 1.1 |
| MongoDB, before | 785 | 2.9 | 3.5 |
| MongoDB, now | 136 | 130 | 3.9 |

Rows loaded in bulk after launch (as `vectors.dst` does) are taken in by the graph in the background too, once a search finds more than 1,000 changes waiting: that search and those made meanwhile measure every row. With `vectors.dst`, the first search with `(index)` is now 0.8 ms on SQLite `:memory:` (its build waits for the insert block, then runs during the exact searches), 53 ms on Redis and 207 ms on MongoDB (exact), against 780 ms before on all three.

**Redis references, MongoDB vector search (2026-12-19).** `database.dst` and `vectors.dst` on Redis and MongoDB, µs per call, median of 3, before (main 382b15c) and after:

| step | Redis before | Redis after | MongoDB before | MongoDB after |
| --- | --: | --: | --: | --: |
| 500 rows + their references, batched | 14,842 | 5,847 | 4,595 | 4,583 |
| 500 rows + a lookup per row (rewritten) | 16,542 | 7,593 | 6,299 | 6,612 |
| insert 2 rows with a vector of 64 | 398 | 206 | 418 | 123 |
| 10 nearest, `(index)`, graph ready | 683 | 498 | 3,607 | 1,259 |

On Redis each of the 500 accounts was checked against `id IN (500 ids)` by walking the list (250,000 comparisons, each reading two numbers with `strtoll`): the list is now sorted once per statement and searched. The purchases' `limit(500)` read 1,016 rows (twice what it wanted, plus 16); it now reads 516 and doubles only when too few hold. On MongoDB the 40 rows the graph proposes were measured by an aggregation (`$map` and `$sum` per document, about 1.3 ms of the server's CPU a search); they are now read with `find` and measured by the program, as on SQLite and Redis. Both also gain from Floats written as text without printf (Ryu's shortest digits, about 20 times faster) and plain decimals read without `strtod`: a vector's 64 numbers go through text on the way in and out. The last row was measured after waiting for the graph built at launch (above).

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
