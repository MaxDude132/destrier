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
`../server/app.dst` and against `server_app.py` under uvicorn with 1 and 2
workers.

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
