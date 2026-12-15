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

4-vCPU cloud container (Intel Xeon 2.1 GHz), Linux 6.18, main at fe75166,
CPython 3.13.18, median of 10 runs, seconds of wall time. All numbers are in
`results.json`. Python's own times move by up to 15% between runs on this
shared machine.

| Benchmark | Python | Destrier 1 thread | Destrier 4 threads | Destrier vs Python (4 threads) |
| --- | ---: | ---: | ---: | ---: |
| `parallel` | 1.749 | 0.131 | 0.038 | 46x faster (Python with 4 processes: 0.684) |
| `objects` | 3.932 | 0.230 | 0.119 | 33x faster |
| `floats` | 1.437 | 0.055 | 0.058 | 25x faster |
| `recursion` | 1.222 | 0.099 | 0.091 | 13x faster |
| `startup` | 0.016 | 0.002 | 0.002 | 8.6x faster |
| `loops` | 3.025 | 0.364 | 0.368 | 8.2x faster |
| `lists` | 0.309 | 0.148 | 0.158 | 2.0x faster |
| `json_data` | 0.816 | 0.716 | 0.734 | 1.1x faster |
| `strings` | 0.216 | 0.278 | 0.214 | 1.0x faster |
| `maps` | 0.306 | 0.400 | 0.454 | 1.5x slower |
| `sqlite` | 0.316 | 0.630 | 1.020 | 3.2x slower |

Web server, requests (or websocket messages) per second, median of 3 runs of
5 s, load client on 2 of the 4 cores:

| Scenario | Destrier | FastAPI, 1 worker | FastAPI, 2 workers |
| --- | ---: | ---: | ---: |
| `json` | 89,993 | 10,451 | 18,169 |
| `database` | 56,822 | 2,162 | 3,302 |
| `connections` | 78,301 | 8,753 | 16,727 |
| `websocket` | 111,293 | 49,078 | 95,839 |
| `body_text` | 915 | 523 | 969 |
| `body_json` | 357 | 238 | 226 |

### Since the first run (d264941, before PRs 69, 70 and 72)

Destrier on one thread: `json_data` 2.33 to 0.72 s, `maps` 1.16 to 0.40 s,
`sqlite` 0.98 to 0.63 s, `strings` 0.39 to 0.28 s; `body_json` 48 to 357
requests a second (the first run's 48 was low by noise: a build of PR 44
gives 78 on this machine).

### Since PR 73 (string key prefixes in map nodes, mimalloc for objects)

Main at f2c8dd2 against this change, built and run back to back on the same
4-vCPU machine (faster than the one above), 7 runs each, median wall time
in seconds:

| Benchmark | Python | Before, 1 thread | After, 1 thread | Before, 4 threads | After, 4 threads |
| --- | ---: | ---: | ---: | ---: | ---: |
| `maps` | 0.17-0.18 | 0.292 | 0.216 | 0.253 | 0.229 |
| `strings` | 0.17-0.19 | 0.190 | 0.155 | 0.205 | 0.133 |
| `json_data` | 0.61-0.76 | 0.593 | 0.412 | 0.486 | 0.436 |
| `objects` | 3.01 | 0.158 | 0.146 | 0.115 | 0.091 |
| `sqlite` | 0.21-0.22 | 0.413 | 0.360 | 0.770 | 0.663 |

Peak memory is up to 8 MB higher with mimalloc (`lists` 25 to 33 MB,
`json_data` 54 to 61 MB). The benchmarks that hardly allocate (`recursion`,
`loops`, `floats`, `parallel`) move by up to 25% either way between builds
for another reason: where the linker puts the program's functions. With the
same code and the same runtime, padding `fibonacci` by 16, 32 or 48 bytes
gives 0.069, 0.081, 0.085 and 0.073 s for `parallel` on one thread; linking
mimalloc moves it, from 0.070 to 0.090 s here. Aligning hot functions (or
LLVM's `-x86-branches-within-32B-boundaries`) would make these numbers
stable; not done yet.

### What is still slower than Python (perf, 1 thread)

- `sqlite`: fixed since (spec item 113): statements are kept prepared and
  `:memory:` reads run on a pool of connections; 0.33 s on 1 thread, 0.21 s
  on 4 (Python 0.26 s) on the same machine. Before: each statement's SQL was
  parsed again, and the reads queued on one connection.
- `maps`: since the change above, lookups compare numbers kept in the
  nodes, but still walk about 15 nodes scattered in memory where a Python
  dict hashes once (`destrier_map_find` 35%, `map_insert_owned` 18%). A B-tree,
  several keys per node, would keep key order with fewer cache misses.
- `strings`: now even with Python on one thread and faster on four.
