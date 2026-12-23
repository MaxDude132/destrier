#!/usr/bin/env python3
"""Times database calls on each database it can reach.

    python3 benchmarks/database/run.py [--rows N] [--lookups N] [--runs N]
        [--small-rows N] [--vectors N] [--searches N] [kind ...]

Builds the programs of this folder with the release `dst` (run
`cargo build --release` first) and runs each on the kinds it supports:

- `database.dst`, the table functions: every kind;
- `unindexed.dst`, the same lookup with no index (raw SQL): SQL kinds;
- `vectors.dst`, similarity search on a `Vector(64)` column: every kind;
- `keys.dst`, stores and declared keys: `redis`.

Kinds: `sqlite` (a file in a temporary folder), `memory` (SQLite in memory)
and the servers named by DESTRIER_POSTGRES_URL and DESTRIER_REDIS_URL (the
same variables as the tests). Each run starts empty: SQL tables are dropped,
and the Redis database is flushed (give it a database number of its own, as
`redis://localhost:6379/9`).
Prints microseconds per call for each step, the median of N runs.

Redis fills `--small-rows` accounts (2,000) instead of `--rows`.
Redis inserts every row of an atomic block in one transaction that watches
the keys it read, which slows each insert as the block grows (about 2.2 ms
per account and its 5 purchases at 1,000 accounts, 3.6 ms at 2,000, 7.9 ms
at 4,000).
"""

import argparse
import os
import statistics
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
DST = os.path.join(ROOT, "target", "release", "dst")

SERVERS = {
    "postgres": "DESTRIER_POSTGRES_URL",
    "redis": "DESTRIER_REDIS_URL",
}
SQL = {"memory", "sqlite", "postgres"}

# program: the kinds it runs on
PROGRAMS = {
    "database": SQL | {"redis"},
    "unindexed": SQL,
    "vectors": SQL | {"redis"},
    "keys": {"redis"},
}
TABLES = "purchase, account, doc, indexed_doc"


def prepare(kind, url):
    """Empties the database of `kind`."""
    if kind == "postgres":
        subprocess.run(["psql", url, "-q", "-c", f"DROP TABLE IF EXISTS {TABLES} CASCADE"],
                       check=True, stderr=subprocess.DEVNULL)
    elif kind == "redis":
        subprocess.run(["redis-cli", "-u", url, "FLUSHDB"], check=True, stdout=subprocess.DEVNULL)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--rows", type=int, default=20000)
    parser.add_argument("--small-rows", type=int, default=2000)
    parser.add_argument("--lookups", type=int, default=2000)
    parser.add_argument("--vectors", type=int, default=10000)
    parser.add_argument("--searches", type=int, default=200)
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--dst", default=DST)
    parser.add_argument("--programs", default=",".join(PROGRAMS))
    parser.add_argument("kinds", nargs="*")
    arguments = parser.parse_args()
    kinds = arguments.kinds or ["memory", "sqlite"] + [
        kind for kind, variable in SERVERS.items() if os.environ.get(variable)
    ]
    folder = tempfile.mkdtemp()
    programs = arguments.programs.split(",")
    for program in programs:
        subprocess.run([arguments.dst, "build", os.path.join(HERE, program + ".dst")], cwd=folder,
                       check=True)
    results = {}
    names = []
    for program in programs:
        for kind in kinds:
            if kind not in PROGRAMS[program]:
                continue
            for run in range(arguments.runs):
                if kind == "memory":
                    url = "sqlite::memory:"
                elif kind == "sqlite":
                    url = f"sqlite:{os.path.join(folder, f'{program}{run}.db')}"
                else:
                    url = os.environ[SERVERS[kind]]
                    prepare(kind, url)
                rows = arguments.small_rows if kind == "redis" else arguments.rows
                environment = dict(os.environ, BENCH_DATABASE=url, BENCH_ROWS=str(rows),
                                   BENCH_LOOKUPS=str(arguments.lookups),
                                   BENCH_VECTORS=str(arguments.vectors),
                                   BENCH_SEARCHES=str(arguments.searches))
                done = subprocess.run([os.path.join(folder, program)], env=environment,
                                      capture_output=True, text=True)
                if done.returncode != 0:
                    print(f"{program} on {kind}: failed\n{done.stderr.strip()}", file=sys.stderr)
                    break
                for line in done.stdout.strip().splitlines():
                    name, _count, _seconds, per = line.split("\t")
                    if name not in names:
                        names.append(name)
                    results.setdefault((kind, name), []).append(float(per))
    kinds = [kind for kind in kinds if any(key[0] == kind for key in results)]
    width = max(len(name) for name in names)
    print(f"microseconds per call, median of {arguments.runs} runs, {arguments.rows} accounts "
          f"({arguments.small_rows} on Redis), {arguments.lookups} lookups, "
          f"{arguments.vectors} vectors, {arguments.searches} searches\n")
    print(f"| {'step'.ljust(width)} | " + " | ".join(kind.rjust(9) for kind in kinds) + " |")
    print(f"| {'-' * width} | " + " | ".join("-" * 8 + ":" for _ in kinds) + " |")
    for name in names:
        cells = []
        for kind in kinds:
            values = results.get((kind, name))
            cells.append(f"{statistics.median(values):9.1f}" if values else " " * 9)
        print(f"| {name.ljust(width)} | " + " | ".join(cells) + " |")


if __name__ == "__main__":
    sys.exit(main())
