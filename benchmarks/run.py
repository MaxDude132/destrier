#!/usr/bin/env python3
"""Builds and times the Destrier benchmarks.

    python3 benchmarks/run.py [--runs N] [--threads 1,4] [name ...]

Builds each benchmark with the release `dst` (run `cargo build --release`
first), runs it N times per thread count and prints the median wall time,
the median CPU time (user + system) and the peak memory. Output is checked
to be the same on every run.
"""

import argparse
import os
import resource
import statistics
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)


def run_once(program, threads, folder):
    environment = dict(os.environ, DESTRIER_THREADS=str(threads))
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    started = time.perf_counter()
    result = subprocess.run([program], cwd=folder, env=environment, capture_output=True)
    wall = time.perf_counter() - started
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    if result.returncode != 0:
        sys.exit(f"{program} exited with {result.returncode}:\n{result.stderr.decode()}")
    cpu = (after.ru_utime - before.ru_utime) + (after.ru_stime - before.ru_stime)
    return wall, cpu, after.ru_maxrss, result.stdout


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--threads", default=f"1,{os.cpu_count()}")
    parser.add_argument("--dst", default=os.path.join(ROOT, "target", "release", "dst"))
    parser.add_argument("names", nargs="*")
    arguments = parser.parse_args()
    names = arguments.names or sorted(
        name[:-4] for name in os.listdir(HERE) if name.endswith(".dst")
    )
    thread_counts = [int(count) for count in arguments.threads.split(",")]
    with tempfile.TemporaryDirectory() as folder:
        print(f"{'benchmark':<18} {'threads':>7} {'wall s':>8} {'cpu s':>8} {'peak MB':>8}")
        for name in names:
            source = os.path.join(HERE, name + ".dst")
            subprocess.run([arguments.dst, "build", source], cwd=folder, check=True)
            program = os.path.join(folder, name)
            expected = None
            for threads in thread_counts:
                walls, cpus = [], []
                for _ in range(arguments.runs):
                    wall, cpu, _, output = run_once(program, threads, folder)
                    if expected is None:
                        expected = output
                    elif output != expected:
                        sys.exit(f"{name}: output changed between runs")
                    walls.append(wall)
                    cpus.append(cpu)
                # ru_maxrss of children is the largest child so far, so
                # measure peak memory with a run of its own.
                peak = peak_memory(program, threads, folder)
                print(
                    f"{name:<18} {threads:>7} {statistics.median(walls):>8.3f}"
                    f" {statistics.median(cpus):>8.3f} {peak / 1024:>8.1f}",
                    flush=True,
                )


def peak_memory(program, threads, folder):
    code = (
        "import os, resource, subprocess, sys;"
        "subprocess.run([sys.argv[1]], cwd=sys.argv[2], stdout=subprocess.DEVNULL,"
        " env=dict(os.environ, DESTRIER_THREADS=sys.argv[3]));"
        "print(resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss)"
    )
    result = subprocess.run(
        [sys.executable, "-c", code, program, folder, str(threads)],
        capture_output=True, check=True, text=True,
    )
    return int(result.stdout)


if __name__ == "__main__":
    main()
