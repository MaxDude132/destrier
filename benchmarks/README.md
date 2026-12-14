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

After `List.append` started reusing a list nothing else holds (item 74 of
docs/spec-questions.md), `library_json` went from 4.23 to 3.43 s on one
thread and from 3.67 to 3.17 s on four; the other benchmarks did not change
beyond noise.
