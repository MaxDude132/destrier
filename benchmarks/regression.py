#!/usr/bin/env python3
"""Checks that a new `dst` did not make any benchmark slower than an old one.

    python3 benchmarks/regression.py --before OLD_MUR --after NEW_MUR
        [--runs N] [--threads 1,4] [--tolerance 0.15] [--min-delta 0.005]
        [--summary FILE] [--json FILE] [name ...]

Builds every benchmark in benchmarks/ and benchmarks/versus_python/ (the
Destrier side only) with both compilers, from the same sources, then runs the
two programs in turn on the same machine, N times each, alternating which one
goes first. Wall times are compared by their medians.

A benchmark counts as slower when its median got more than `--tolerance`
slower (0.15 is 15%) and more than `--min-delta` seconds slower, which keeps
the few-millisecond programs from tripping on noise. Every slower benchmark
is then timed again with twice the runs, and only the ones that are still
slower fail the check: a busy moment on a shared CI runner rarely lands twice
on the same benchmark.

Prints a table, writes it as Markdown to `--summary` (the job summary on
GitHub Actions), prints a `::error` line for each benchmark that got slower,
and exits with 1 when there is one. A benchmark the old compiler cannot
build is listed as new and not compared.
"""

import argparse
import json
import os
import statistics
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
FOLDERS = [HERE, os.path.join(HERE, "versus_python")]


def find_benchmarks(names):
    found = {}
    for folder in FOLDERS:
        for entry in sorted(os.listdir(folder)):
            if entry.endswith(".dst"):
                found.setdefault(entry[:-4], os.path.join(folder, entry))
    if not names:
        return found
    missing = [name for name in names if name not in found]
    if missing:
        sys.exit(f"no benchmark named {', '.join(missing)}")
    return {name: found[name] for name in names}


def build(dst, source, folder):
    """Builds `source` into `folder`; returns the program's path, or None."""
    os.makedirs(folder, exist_ok=True)
    done = subprocess.run([dst, "build", source], cwd=folder, capture_output=True, text=True)
    if done.returncode != 0:
        return None, done.stderr.strip() or done.stdout.strip()
    return os.path.join(folder, os.path.basename(source)[:-4]), None


def run_once(program, threads):
    environment = dict(os.environ, DESTRIER_THREADS=str(threads))
    started = time.perf_counter()
    done = subprocess.run([program], cwd=os.path.dirname(program), env=environment,
                          capture_output=True)
    wall = time.perf_counter() - started
    if done.returncode != 0:
        sys.exit(f"{program} exited with {done.returncode}:\n{done.stderr.decode()}")
    return wall, done.stdout


def time_pair(before, after, threads, runs):
    """Runs the two programs `runs` times each, interleaved."""
    run_once(before, threads)  # warm the file cache
    run_once(after, threads)
    walls = {"before": [], "after": []}
    outputs = {}
    for index in range(runs):
        order = [("before", before), ("after", after)]
        if index % 2:
            order.reverse()
        for side, program in order:
            wall, output = run_once(program, threads)
            walls[side].append(wall)
            outputs[side] = output
    return (statistics.median(walls["before"]), statistics.median(walls["after"]),
            outputs["before"] != outputs["after"])


def slower(row, tolerance, min_delta):
    return (row["after"] > row["before"] * (1 + tolerance)
            and row["after"] - row["before"] > min_delta)


def markdown(rows, notes, tolerance, regressed, before_label, after_label):
    lines = []
    if regressed:
        lines.append(f"### :x: {len(regressed)} benchmark timing(s) more than "
                     f"{tolerance:.0%} slower")
    else:
        lines.append(f"### :white_check_mark: No benchmark more than {tolerance:.0%} slower")
    lines.append("")
    lines.append(f"Median wall time in seconds, `{before_label}` (before) against "
                 f"`{after_label}` (after), timed in turn on the same runner.")
    lines.append("")
    lines.append("| Benchmark | Threads | Before | After | Change | |")
    lines.append("| --- | ---: | ---: | ---: | ---: | --- |")
    for row in rows:
        change = row["after"] / row["before"] - 1
        mark = ":x: slower" if any(row is other for other in regressed) else (
            ":warning: slower once, not on the retry" if row.get("retried") else "")
        if row.get("output_changed"):
            mark = (mark + " (output changed)").strip()
        lines.append(f"| `{row['name']}` | {row['threads']} | {row['before']:.3f} | "
                     f"{row['after']:.3f} | {change:+.1%} | {mark} |")
    for note in notes:
        lines.append("")
        lines.append(note)
    return "\n".join(lines) + "\n"


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--before", required=True, help="the old dst")
    parser.add_argument("--after", required=True, help="the new dst")
    parser.add_argument("--before-label", default="before")
    parser.add_argument("--after-label", default="after")
    parser.add_argument("--runs", type=int, default=10)
    parser.add_argument("--threads", default=f"1,{os.cpu_count()}")
    parser.add_argument("--tolerance", type=float, default=0.15)
    parser.add_argument("--min-delta", type=float, default=0.005)
    parser.add_argument("--summary", help="append the results as Markdown to this file")
    parser.add_argument("--json", help="write the results to this file")
    parser.add_argument("names", nargs="*")
    arguments = parser.parse_args()
    arguments.before = os.path.abspath(arguments.before)
    arguments.after = os.path.abspath(arguments.after)
    thread_counts = sorted({int(count) for count in arguments.threads.split(",")})
    benchmarks = find_benchmarks(arguments.names)

    rows, notes = [], []
    print(f"{'benchmark':<18} {'threads':>7} {'before s':>9} {'after s':>9} {'change':>8}")
    with tempfile.TemporaryDirectory() as folder:
        programs = {}
        for name, source in benchmarks.items():
            after, error = build(arguments.after, source, os.path.join(folder, "after"))
            if after is None:
                sys.exit(f"the new dst cannot build {name}:\n{error}")
            before, error = build(arguments.before, source, os.path.join(folder, "before"))
            if before is None:
                notes.append(f"`{name}` is new or uses something the old compiler does "
                             f"not have, so it was not compared.")
                print(f"{name:<18} skipped: the old dst cannot build it")
                continue
            programs[name] = (before, after)
            for threads in thread_counts:
                median_before, median_after, changed = time_pair(before, after, threads,
                                                                 arguments.runs)
                row = {"name": name, "threads": threads, "before": median_before,
                       "after": median_after, "output_changed": changed}
                rows.append(row)
                print(f"{name:<18} {threads:>7} {median_before:>9.3f} {median_after:>9.3f}"
                      f" {median_after / median_before - 1:>+8.1%}", flush=True)

        regressed = []
        for row in rows:
            if not slower(row, arguments.tolerance, arguments.min_delta):
                continue
            before, after = programs[row["name"]]
            print(f"{row['name']} on {row['threads']} thread(s) looks slower; timing it again")
            row["first"] = {"before": row["before"], "after": row["after"]}
            row["before"], row["after"], again = time_pair(before, after, row["threads"],
                                                          arguments.runs * 2)
            row["output_changed"] = row["output_changed"] or again
            row["retried"] = True
            print(f"{row['name']:<18} {row['threads']:>7} {row['before']:>9.3f}"
                  f" {row['after']:>9.3f} {row['after'] / row['before'] - 1:>+8.1%}", flush=True)
            if slower(row, arguments.tolerance, arguments.min_delta):
                regressed.append(row)

    for row in regressed:
        print(f"::error title=Benchmark slower::{row['name']} on {row['threads']} thread(s) "
              f"went from {row['before']:.3f} s to {row['after']:.3f} s "
              f"({row['after'] / row['before'] - 1:+.1%}), over the "
              f"{arguments.tolerance:.0%} tolerance")
    if any(row["output_changed"] for row in rows):
        notes.append("Some benchmarks printed something different with the new compiler; "
                     "check that they still do the same work.")
    report = markdown(rows, notes, arguments.tolerance, regressed,
                      arguments.before_label, arguments.after_label)
    if arguments.summary:
        with open(arguments.summary, "a") as out:
            out.write(report)
    if arguments.json:
        with open(arguments.json, "w") as out:
            json.dump({"tolerance": arguments.tolerance, "min_delta": arguments.min_delta,
                       "runs": arguments.runs, "rows": rows, "notes": notes}, out, indent=2)
    print()
    print(report)
    sys.exit(1 if regressed else 0)


if __name__ == "__main__":
    main()
