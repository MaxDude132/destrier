# Benchmarks

Small Murmur programs that exercise the parallel runtime, and a script that
builds and times them:

```sh
cargo build --release
python3 benchmarks/run.py                 # every benchmark, 1 thread and all cores
python3 benchmarks/run.py --runs 10 --threads 1,2,4 small_tasks
```

| Benchmark | What it stresses |
| --- | --- |
| `fan_out` | independent slow calls, a parallel `map`, a loop whose pure line runs ahead |
| `small_tasks` | a recursion with two independent calls per level (4 million blocks), a short function called 2 million times |
| `effects` | 20,000 ordered prints with pure work around them, two files written on their own targets |
| `reference_counts` | short-lived strings, objects and lists, `with` copies, a map rebuilt key by key |
| `library_json` | `to_json` and `parse` / `parse<T>` on 40,000 objects |

`run.py` prints the median wall time, the median CPU time and the peak
memory of each, and stops if a program's output changes between runs.

## Regression guard

`regression.py` compares two compilers on every benchmark here and in
`versus_python/` (the Murmur side only). CI runs it after each push to main
against the commit before; see "Benchmark guard on main" in
docs/contributing/tests.md.

```sh
python3 benchmarks/regression.py --before old/mur --after target/release/mur
python3 benchmarks/regression.py --before old/mur --after new/mur --runs 20 json_data maps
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

## Web server

`server/app.mur` is an app with one route per kind of load, and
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
- **Large bodies.** The request reached Murmur as length-prefixed fields that
  a Murmur function split by slicing the rest of the text once per field,
  counting characters each time; the runtime now splits it in one pass
  (`server_fields`), and counting characters reads 8 bytes at a time.
- **Smaller things.** The request log line is one `write` instead of a
  `fprintf` that locks `stderr`; `stdout` is flushed after a request only
  when the handler printed; a keep-alive connection reads the next request
  without a `poll` first when it has already arrived.

Not changed then: each connection still had a thread of its own (see
"An event loop" below).

### Reading JSON bodies faster (item 106)

`parse<T>` of the 1 MB body still called a Murmur function for each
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

### An event loop (item 111)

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
