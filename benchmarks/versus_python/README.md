# Destrier against Python

Each `name.dst` here has a Python twin, `name.py`, that does the same work
and prints exactly the same output. The Python side is written the way a
Python programmer would write it (loops, dicts, dataclasses, `sqlite3`), not
translated line by line; the Destrier side uses folds, maps and immutable
values, as Destrier has no mutation.

```sh
cargo build --release
python3 benchmarks/versus_python/run.py --runs 10 --threads 1,2,4 --json results.json
# web server: the same app with FastAPI (needs fastapi uvicorn uvloop httptools websockets)
python3 benchmarks/versus_python/server.py --python path/to/python
```

`run.py` builds each Destrier program, runs it on each thread count, runs the
Python program (and `name_processes.py` with one process per thread, when
there is one), and prints the median wall time, CPU time and peak memory
(GNU `time`, `/usr/bin/time`). It stops if any two outputs differ.
`server.py` runs the scenarios of `../server/run.py` against
`../server/app.dst`, against `server_app.py` under uvicorn with 1 and 2
workers, and against the Rust app.

## Rust twins

`rust/` is a Cargo crate (its own workspace, not the compiler's) with a Rust
twin of each program: `rust/src/bin/name.rs`, plus `parallel_threads.rs`,
the twelve calls spread over `DESTRIER_THREADS` threads as
`parallel_processes.py` does with processes. They are written the way a Rust
programmer would write them: `Vec`, `HashMap`, iterators, structs that
derive `Hash`, and the usual crates where the others use a library
(`regex`, `sha2`, `serde_json`, `rusqlite` with cached statements). The
release profile adds `lto = true` and `codegen-units = 1`. `parallel.rs`
passes its arguments through `std::hint::black_box`: without it LLVM sees
that `fibonacci` has no effects and calls it once per distinct argument.

`rust/src/bin/server.rs` is the web app with axum 0.8 on tokio (one worker
thread per core), the same routes and SQLite tables as `server_app.py`, one
rusqlite connection per worker thread, and the store as a `Mutex<HashMap>`
shared by every request.

`run.py` and `server.py` build the crate with `cargo build --release` and
add a `rust` row (and `rust N threads` for `parallel`); `--no-rust` leaves
it out. Every Rust twin prints the same output as its Python twin (checked
on 18 December); none has been timed yet.

| Benchmark | What it does |
| --- | --- |
| `recursion` | naive `fibonacci(35)`, 30 million calls |
| `loops` | 20 million steps of integer arithmetic folded into a total |
| `floats` | a 600 x 400 Mandelbrot set, up to 200 steps a point |
| `lists` | a million numbers: map, filter, sort, sum |
| `maps` | count 500,000 words from 20,000 distinct ones, read the counts back |
| `strings` | 200,000 lines joined, split, replaced, uppercased, split into words |
| `objects` | 300,000 small objects made and copied, one walked 2 million steps with `with` |
| `json_data` | 2,000 orders of 20 items to JSON, back into classes and as values |
| `parallel` | twelve independent `fibonacci(30/31)` calls (Python: in a row, and with processes) |
| `sqlite` | 20,000 inserts in a transaction, 20,000 reads by key, 200 counts, one sorted read |
| `startup` | print one line |
| `class_keys` | count 500,000 points among 20,000 distinct ones, keyed by a class (Python: a frozen dataclass) |
| `patterns` | 200,000 log lines searched with two regular expressions, then each line's SHA-256 |

## Results

4-vCPU cloud container (Intel Xeon 2.3 GHz), Linux, main at d462c23,
CPython 3.13.18, median of 10 runs, seconds of wall time. All numbers are in
`results.json`. Runs vary by 5 to 10% on this shared machine.

| Benchmark | Python | Destrier 1 thread | Destrier 4 threads | Destrier vs Python (4 threads) |
| --- | ---: | ---: | ---: | ---: |
| `parallel` | 1.120 | 0.080 | 0.025 | 44x faster (Python with 4 processes: 0.379) |
| `objects` | 2.646 | 0.115 | 0.063 | 42x faster |
| `recursion` | 0.791 | 0.059 | 0.019 | 41x faster |
| `loops` | 1.974 | 0.066 | 0.067 | 29x faster |
| `floats` | 0.911 | 0.033 | 0.033 | 28x faster |
| `startup` | 0.011 | 0.002 | 0.001 | 7.7x faster |
| `lists` | 0.232 | 0.104 | 0.087 | 2.6x faster |
| `json_data` | 0.689 | 0.286 | 0.292 | 2.4x faster |
| `sqlite` | 0.196 | 0.201 | 0.161 | 1.2x faster |
| `strings` | 0.155 | 0.162 | 0.130 | 1.2x faster |
| `maps` | 0.160 | 0.176 | 0.180 | 1.1x slower |

### Rerun on 17 December

Main at 65bad59 against main of 15 December (d462c23), built and run on the
same 4-core container (Intel Xeon 2.1 GHz, slower than the one above: Python
takes about 1.4 times as long), CPython 3.13, median of 10 runs (all numbers in
`results-2026-12-17.json`). `class_keys`
and `patterns` are new and cannot be built by the version of 15 December.

| Benchmark | Python | 15 Dec, 1 thread | now, 1 thread | now, 4 threads | vs Python, 15 Dec (4 threads) | vs Python, now (4 threads) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `objects` | 3.546 | 0.148 | 0.140 | 0.080 | 43x faster | 44x faster |
| `parallel` | 1.578 | 0.133 | 0.134 | 0.041 | 39x faster | 39x faster |
| `recursion` | 1.145 | 0.089 | 0.093 | 0.033 | 39x faster | 35x faster |
| `loops` | 2.773 | 0.111 | 0.105 | 0.106 | 27x faster | 26x faster |
| `floats` | 1.229 | 0.050 | 0.047 | 0.047 | 25x faster | 26x faster |
| `startup` | 0.016 | 0.002 | 0.002 | 0.002 | 7.8x faster | 6.8x faster |
| `class_keys` | 0.771 | | 0.256 | 0.252 | | 3.1x faster |
| `lists` | 0.262 | 0.116 | 0.123 | 0.113 | 2.5x faster | 2.3x faster |
| `json_data` | 0.662 | 0.372 | 0.367 | 0.346 | 2.0x faster | 1.9x faster |
| `maps` | 0.221 | 0.263 | 0.188 | 0.186 | 1.1x slower | 1.2x faster |
| `sqlite` | 0.253 | 0.288 | 0.237 | 0.205 | 1.4x faster | 1.2x faster |
| `strings` | 0.200 | 0.195 | 0.196 | 0.175 | 1.1x faster | 1.1x faster |
| `patterns` | 0.348 | | 1.054 | 1.089 | | 3.1x slower |

Destrier is now faster than Python on 12 of 13. `maps` went from 1.1x
slower to 1.2x faster (PRs 153 and earlier: 0.263 to 0.188 s), and `sqlite`
on one thread from 0.288 to 0.237 s. Timed again in turn (15 runs each),
`recursion` and `parallel` are the same on both versions, `sqlite` on 4
threads is within noise (0.188 against 0.202 s, ranges overlapping), and
`lists` is 5% slower.

`patterns` is the new weak spot: 3.1x slower than Python's `re` and
`hashlib`. Under perf, 36% of its time is the regular expression engine
(`regex_add` 24%, `destrier_regex_execute` 12%, a Pike VM that keeps every
match in step, where Python's backtracking engine stops at the first) and
12% copying (`memmove`); SHA-256 is 5%. Threads do not help: the work is
three `map`s over the lines whose calls are short.

Web server against FastAPI on this machine (requests or messages per
second, median of 3 runs of 5 s):

| Scenario | Destrier | FastAPI, 1 worker | FastAPI, 2 workers |
| --- | ---: | ---: | ---: |
| `json` | 109,266 | 10,065 | 21,815 |
| `database` | 63,436 | 1,974 | 3,543 |
| `store` | 69,190 | 10,481 | 20,541 |
| `references` | 18,918 | 727 | 2,255 |
| `connections` | 113,557 | 9,862 | 19,298 |
| `websocket` | 158,520 | 47,759 | 111,522 |
| `idle` | 101,866 | 10,105 | 21,144 |
| `body_text` | 1,792 | 664 | 701 |
| `body_json` | 501 | 283 | 591 |

Destrier wins 8 of 9 against two FastAPI workers. `body_json` (a 1 MB JSON
body read into a class) is 1.2x slower than two workers and 1.8x faster
than one; on the machine above it beat both. With 2 workers, FastAPI's
`store` counts per process, where Destrier's store is shared by every
request.

### Over 15 December

Three versions built and run one after the other on the same machine: the
morning (d264941, when this folder was written), the afternoon (fe75166,
after PRs 69, 70 and 72) and the evening (d462c23, after PRs 74 to 85).
Destrier seconds on one thread, and the speed-up over Python on 4 threads at
the start and the end of the day (against the same Python timings):

| Benchmark | Morning | Afternoon | Evening | Day gain | vs Python, morning | vs Python, evening |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `json_data` | 1.561 | 0.484 | 0.286 | 5.46x | 2.0x slower | 2.4x faster |
| `maps` | 0.773 | 0.257 | 0.176 | 4.40x | 4.5x slower | 1.1x slower |
| `sqlite` | 0.674 | 0.332 | 0.201 | 3.34x | 5.4x slower | 1.2x faster |
| `loops` | 0.208 | 0.215 | 0.066 | 3.13x | 9.5x faster | 29x faster |
| `strings` | 0.247 | 0.174 | 0.162 | 1.53x | 1.0x slower | 1.2x faster |
| `objects` | 0.153 | 0.149 | 0.115 | 1.33x | 24x faster | 42x faster |
| `floats` | 0.035 | 0.035 | 0.033 | 1.05x | 24x faster | 28x faster |
| `lists` | 0.108 | 0.109 | 0.104 | 1.04x | 2.3x faster | 2.6x faster |
| `recursion` | 0.056 | 0.056 | 0.059 | 0.94x | 14x faster | 41x faster |
| `parallel` | 0.068 | 0.068 | 0.080 | 0.85x | 50x faster | 44x faster |

`parallel` and `recursion` got slower on one thread (0.068 to 0.080 s and
0.056 to 0.059 s; the run-to-run ranges do not overlap). 98% of
`parallel`'s time is in the generated `fibonacci`, so it is a code
generation change, not yet pinned down. `recursion` on 4 threads went from
0.055 to 0.019 s: its two calls now run in parallel.

### Web server

Requests (or websocket messages) per second, median of 3 runs of 5 s, load
client on 2 of the 4 cores. Morning and afternoon used their own copy of
`../server/`; `idle` (64 busy connections while 10,000 more stay open) is
new since then.

| Scenario | Destrier morning | afternoon | evening | FastAPI, 1 worker | FastAPI, 2 workers |
| --- | ---: | ---: | ---: | ---: | ---: |
| `json` | 100,695 | 119,521 | 159,356 | 14,669 | 30,076 |
| `database` | 71,763 | 75,628 | 100,135 | 2,943 | 3,742 |
| `connections` | 81,308 | 96,530 | 183,503 | 13,284 | 27,114 |
| `websocket` | 121,562 | 143,507 | 177,149 | 67,825 | 138,833 |
| `idle` | | | 133,370 | 15,740 | 30,061 |
| `body_text` | 1,058 | 1,032 | 1,480 | 765 | 1,511 |
| `body_json` | 76 | 547 | 679 | 445 | 458 |

### What is still slower than Python (perf, 1 thread)

- `maps` (1.1x slower): `destrier_map_find` is 39% of the time, comparing
  keys down a sorted tree where a Python dict hashes once.
- `sqlite` and `strings` tie with Python on one thread (both win on 4).
  Over 40% of `sqlite` is inside SQLite itself (`sqlite3VdbeExec`, btree);
  `strings` is allocation and release of every line and word.
- `lists` peaks at 33 MB against 25 MB in the morning, after the allocator
  change (Python: 81 MB).
