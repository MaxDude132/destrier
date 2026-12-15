# Murmur against Python

Each `name.mur` here has a Python twin, `name.py`, that does the same work
and prints exactly the same output. The Python side is written the way a
Python programmer would write it (loops, dicts, dataclasses, `sqlite3`), not
translated line by line; the Murmur side uses folds, maps and immutable
values, as Murmur has no mutation.

```sh
cargo build --release
python3 benchmarks/versus_python/run.py --runs 10 --threads 1,2,4 --json results.json
# web server: the same app with FastAPI (needs fastapi uvicorn uvloop httptools websockets)
python3 benchmarks/versus_python/server.py --python path/to/python
```

`run.py` builds each Murmur program, runs it on each thread count, runs the
Python program (and `name_processes.py` with one process per thread, when
there is one), and prints the median wall time, CPU time and peak memory
(GNU `time`, `/usr/bin/time`). It stops if any two outputs differ.
`server.py` runs the scenarios of `../server/run.py` against
`../server/app.mur` and against `server_app.py` under uvicorn with 1 and 2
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

4-vCPU cloud container (Intel Xeon 2.1 GHz), Linux 6.18, main at d264941,
CPython 3.13.18, median of 10 runs, seconds of wall time. All numbers are in
`results.json`.

| Benchmark | Python | Murmur 1 thread | Murmur 4 threads | Murmur vs Python (4 threads) |
| --- | ---: | ---: | ---: | ---: |
| `parallel` | 1.629 | 0.116 | 0.036 | 45x faster (Python with 4 processes: 0.573) |
| `objects` | 3.928 | 0.230 | 0.121 | 32x faster |
| `floats` | 1.292 | 0.053 | 0.055 | 23x faster |
| `recursion` | 1.245 | 0.080 | 0.083 | 15x faster |
| `startup` | 0.018 | 0.002 | 0.002 | 11x faster |
| `loops` | 3.006 | 0.363 | 0.370 | 8.1x faster |
| `lists` | 0.291 | 0.155 | 0.129 | 2.2x faster |
| `strings` | 0.189 | 0.394 | 0.254 | 1.3x slower |
| `json_data` | 0.823 | 2.329 | 1.930 | 2.3x slower |
| `maps` | 0.238 | 1.159 | 1.153 | 4.8x slower |
| `sqlite` | 0.257 | 0.976 | 1.279 | 5.0x slower |

Web server, requests (or websocket messages) per second, median of 3 runs of
5 s, load client on 2 of the 4 cores:

| Scenario | Murmur | FastAPI, 1 worker | FastAPI, 2 workers |
| --- | ---: | ---: | ---: |
| `json` | 80,442 | 10,793 | 21,269 |
| `database` | 57,122 | 2,122 | 3,621 |
| `connections` | 64,019 | 9,528 | 19,540 |
| `websocket` | 100,186 | 52,642 | 110,533 |
| `body_text` | 929 | 618 | 1,185 |
| `body_json` | 48 | 297 | 303 |

### Where the time goes in the slow ones (perf, 1 thread)

- `sqlite`: 43% in `murmur_list_map_keyed`, which compares every pair of
  the 20,000 items of a `map` whose function has effects to find conflicting
  writes, even though no item writes. SQLite is also parsed again for every
  statement. More threads make it slower (0.98 s to 1.28 s).
- `maps`: a map is an immutable sorted tree; every `with` copies a path of
  nodes (`murmur_release` 20%, `map_insert`, malloc) and compares strings
  (`murmur_compare_string` + `memcmp` 28%). No in-place reuse as `List.append`
  has.
- `json_data`: `murmur_retain` / `murmur_release` 30%, then malloc and free.
- `strings`: `memcmp` 18% (substring search), `murmur_string_case`, malloc.
- `body_json` served 78 requests a second after PR 44 and 48 now.
