#!/usr/bin/env python3
"""Times each Destrier benchmark in this folder against the Python program and
the Rust program of the same name.

    python3 benchmarks/versus_python/run.py [--runs N] [--threads 1,4]
        [--python python3] [--no-rust] [--json results.json] [name ...]

Builds each `name.dst` with the release `dst` (run `cargo build --release`
first) and runs it N times per thread count (DESTRIER_THREADS), then runs
`name.py` N times, and `name_processes.py` too when there is one, then the
Rust twin `rust/src/bin/name.rs` (built once with `cargo build --release`
in `rust/`; --no-rust skips it) and `name_threads.rs` too when there is one,
on each thread count above 1. Prints
the median wall time, the median CPU time (user + system) and the peak
memory of each (with GNU time, /usr/bin/time), and the time `dst build` took. Stops if a program's output
differs from the others': each pair must print the same thing.
"""

import argparse
import json
import os
import resource
import statistics
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
RUST = os.path.join(HERE, "rust")


def run_once(command, environment, folder):
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    started = time.perf_counter()
    result = subprocess.run(command, cwd=folder, env=environment, capture_output=True)
    wall = time.perf_counter() - started
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    if result.returncode != 0:
        sys.exit(f"{command[-1]} exited with {result.returncode}:\n{result.stderr.decode()}")
    cpu = (after.ru_utime - before.ru_utime) + (after.ru_stime - before.ru_stime)
    return wall, cpu, result.stdout


def peak_memory(command, environment, folder):
    # GNU time reports the peak resident memory of the program alone (the
    # ru_maxrss of a child forked from Python counts Python's own pages).
    done = subprocess.run(
        ["/usr/bin/time", "-f", "%M", *command],
        cwd=folder, env=environment, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
        check=True,
    )
    return int(done.stderr.strip().splitlines()[-1]) / 1024


def measure(label, command, environment, folder, runs, expected):
    walls, cpus = [], []
    run_once(command, environment, folder)  # warm the file cache
    for _ in range(runs):
        wall, cpu, output = run_once(command, environment, folder)
        if output != expected[0]:
            if expected[0] is None:
                expected[0] = output
            else:
                sys.exit(f"{label}: the output differs:\n{output.decode()}\n---\n{expected[0].decode()}")
        walls.append(wall)
        cpus.append(cpu)
    return {
        "wall": statistics.median(walls),
        "wall_min": min(walls),
        "wall_max": max(walls),
        "cpu": statistics.median(cpus),
        "peak_mb": peak_memory(command, environment, folder),
    }


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--threads", default=f"1,{os.cpu_count()}")
    parser.add_argument("--python", default="python3")
    parser.add_argument("--dst", default=os.path.join(ROOT, "target", "release", "dst"))
    parser.add_argument("--no-rust", action="store_true", help="leave out the Rust twins")
    parser.add_argument("--json", help="also write the results to this file")
    parser.add_argument("names", nargs="*")
    arguments = parser.parse_args()
    names = arguments.names or sorted(
        name[:-4] for name in os.listdir(HERE) if name.endswith(".dst")
    )
    thread_counts = [int(count) for count in arguments.threads.split(",")]
    rust = None
    if not arguments.no_rust:
        subprocess.run(["cargo", "build", "--release", "--quiet"], cwd=RUST, check=True)
        rust = os.path.join(RUST, "target", "release")
    results = {}
    print(f"{'benchmark':<12} {'program':<18} {'wall s':>8} {'cpu s':>8} {'peak MB':>8}")
    with tempfile.TemporaryDirectory() as folder:
        for name in names:
            started = time.perf_counter()
            subprocess.run([arguments.dst, "build", os.path.join(HERE, name + ".dst")],
                           cwd=folder, check=True)
            rows = {"build_seconds": time.perf_counter() - started}
            expected = [None]
            programs = [
                (f"destrier {threads} thread{'s' if threads > 1 else ''}", [os.path.join(folder, name)],
                 dict(os.environ, DESTRIER_THREADS=str(threads)))
                for threads in thread_counts
            ]
            programs.append(("python", [arguments.python, os.path.join(HERE, name + ".py")], dict(os.environ)))
            processes = os.path.join(HERE, name + "_processes.py")
            if os.path.exists(processes):
                for threads in thread_counts[1:]:
                    programs.append((f"python {threads} processes", [arguments.python, processes],
                                     dict(os.environ, DESTRIER_THREADS=str(threads))))
            if rust:
                programs.append(("rust", [os.path.join(rust, name)], dict(os.environ)))
                threaded = os.path.join(rust, name + "_threads")
                if os.path.exists(threaded):
                    for threads in thread_counts[1:]:
                        programs.append((f"rust {threads} threads", [threaded],
                                         dict(os.environ, DESTRIER_THREADS=str(threads))))
            for label, command, environment in programs:
                row = measure(f"{name} ({label})", command, environment, folder, arguments.runs, expected)
                rows[label] = row
                print(f"{name:<12} {label:<18} {row['wall']:>8.3f} {row['cpu']:>8.3f} {row['peak_mb']:>8.1f}",
                      flush=True)
            results[name] = rows
    if arguments.json:
        with open(arguments.json, "w") as out:
            json.dump(results, out, indent=2)


if __name__ == "__main__":
    main()
