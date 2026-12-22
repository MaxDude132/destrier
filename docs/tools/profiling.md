# Profiling a program

Programs built by `dst` can be profiled as they are, with the system's sampling profiler: no special build, no debug information. Every function has a symbol (in a large program, `read.` for your own function `read`, so that it is not taken for one of C's), and the program keeps frame pointers, so the profiler can walk the stack from any sample and show who called what, across the threads of the pool.

## With perf on Linux

Install perf (`sudo apt install linux-tools-generic` on Ubuntu, `sudo dnf install perf` on Fedora), then:

```sh
dst build app.dst                 # writes ./app
perf record -g ./app              # runs it, writes perf.data
perf report                       # interactive; or:
perf report --stdio --no-children # where the time is spent, with the callers below each function
perf report --stdio --children    # the time spent in each function and everything it called
```

`-g` asks for call graphs, walked through the frame pointers. Arguments after the program are its own (`perf record -g ./app --port 8000`). For a server, start it under `perf record -g` and stop it with Ctrl-C once the load is done, or attach to a running one for a while: `perf record -g -p $(pidof app) -- sleep 30`.

If perf says it has no permission, either run it with `sudo` or allow profiling for your user with `sudo sysctl kernel.perf_event_paranoid=1`. In a container perf may only have software events (`task-clock`): profiles are still right, sampled by time instead of CPU cycles.

For a flame graph, fold the stacks with [inferno](https://github.com/jonhoo/inferno) (`cargo install inferno`) or Brendan Gregg's [FlameGraph](https://github.com/brendangregg/FlameGraph) scripts:

```sh
perf script | inferno-collapse-perf | inferno-flamegraph > app.svg
```

The program runs on a pool of threads (one per core). The stacks of work run on the pool end in the pool's own functions (below), so the samples of all threads add up per Destrier function. To see the work alone, without the time threads spend handing work to each other, run with `DESTRIER_THREADS=1`.

On macOS, the same symbols and frame pointers serve Instruments' Time Profiler (`xcrun xctrace record --template 'Time Profiler' --launch -- ./app`) and `sample`.

## Reading the names

Destrier functions keep their names. The compiler also writes functions of its own for parts of a function that can run on another thread, named after the function they belong to:

| Name | What it is |
| --- | --- |
| `fibonacci`, `Item.price`, `read_back.look` | A function, a method, a function declared inside another |
| `destrier.script` | The program's top-level statements |
| `report.line12` | The statement on line 12 of `report`, in a block whose statements run in parallel (the lines `dst graph` shows); `shapes.dst.line4` when the function is in another file, and `<sql>.line176` or the like in code the compiler writes itself (database queries, servers) |
| `lines.for.body.14`, `destrier.script.line17.for.prepare.2` | The body of a `for` loop, or the part that prepares its items, in the function or statement before it (the number only makes the name unique) |
| `count.value.8`, `read_back.look.bound.14` | A function used as a value (`list.map(count)`); `bound` when it carries values it captured |
| `adapter.10` | How the runtime calls a function value: the time is in the function it calls, just above it |
| `retain.4`, `release.5`, `drop.Item`, `drop.closure.15` | Reference counting: taking a value, letting it go, freeing an object |
| `destrier_...` | The runtime: `destrier_map_find`, `destrier_list_append_owned`, `destrier_sql_run` |
| `run_node`, `help_until_done`, `worker_main`, `run_on_pool`, `batch_chunk` | The thread pool running a statement or a chunk of a parallel `for` |
| `sqlite3...`, `mbedtls_...` | SQLite and Mbed TLS, linked into programs that use `sql` |
| `mi_...`, `_mi_...` | mimalloc, which allocates Destrier objects (strings, lists, maps, class instances) |

A call in tail position (the last thing a function does, often a recursive call) replaces the caller's frame, so the caller is not on the stack: that is how Destrier's recursion runs in constant space.

## What it costs

Keeping frame pointers takes one register and two instructions per call. Measured on the benchmarks in `benchmarks/` and `benchmarks/versus_python/` (median of 21 runs on one and four threads), the cost was within noise, under 2%, for JSON, text, maps, SQLite, effects and loops, and 5 to 7% for code that is almost only calls to tiny functions (naive recursive `fibonacci`). Like Go, and like Fedora, Ubuntu and macOS for their own programs, Destrier keeps them by default, so that the program running in production is the one you can profile.

To build without them, set `DESTRIER_FRAME_POINTERS=0` when building: `DESTRIER_FRAME_POINTERS=0 dst build app.dst`. Perf's call graphs are then mostly wrong: callers are missing or made up. SQLite, Mbed TLS and mimalloc, compiled once with `dst` itself, keep theirs either way.
