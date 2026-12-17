#!/usr/bin/env python3
"""Times database calls on each database it can reach.

    python3 benchmarks/database/run.py [--rows N] [--lookups N] [--runs N] [kind ...]

Builds database.dst with the release `dst` (run `cargo build --release`
first), then runs it on each kind given (default: all it can reach):
`sqlite` (a file in a temporary folder), `memory` (SQLite in memory), and
`postgres`, `mysql`, `mariadb` from DESTRIER_POSTGRES_URL,
DESTRIER_MYSQL_URL and DESTRIER_MARIADB_URL (the same variables as the
tests). The tables are dropped first, so each run starts empty. Prints
microseconds per call for each step, the median of N runs.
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
    "mysql": "DESTRIER_MYSQL_URL",
    "mariadb": "DESTRIER_MARIADB_URL",
}

def empty(kind, url):
    """Drops the benchmark's tables from a server's database."""
    if kind == "postgres":
        subprocess.run(["psql", url, "-q", "-c",
                        "DROP TABLE IF EXISTS purchase, account CASCADE"], check=True,
                       stderr=subprocess.DEVNULL)
    else:
        # mysql://user:password@host:port/name
        rest = url.split("://", 1)[1]
        auth, place = rest.split("@", 1)
        user, _, password = auth.partition(":")
        host_port, _, name = place.partition("/")
        host, _, port = host_port.partition(":")
        subprocess.run(["mysql", "-u", user, f"-p{password}", "-h", host, "-P", port or "3306",
                        name, "-e", "DROP TABLE IF EXISTS purchase, account"], check=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--rows", type=int, default=20000)
    parser.add_argument("--lookups", type=int, default=2000)
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("kinds", nargs="*")
    arguments = parser.parse_args()
    kinds = arguments.kinds or ["memory", "sqlite"] + [
        kind for kind, variable in SERVERS.items() if os.environ.get(variable)
    ]
    folder = tempfile.mkdtemp()
    program = os.path.join(folder, "database")
    subprocess.run([DST, "build", os.path.join(HERE, "database.dst")], cwd=folder, check=True)
    results = {}
    names = []
    for kind in kinds:
        for run in range(arguments.runs):
            if kind == "memory":
                url = "sqlite::memory:"
            elif kind == "sqlite":
                path = os.path.join(folder, f"bench{run}.db")
                url = f"sqlite:{path}"
            else:
                url = os.environ[SERVERS[kind]]
                empty(kind, url)
            environment = dict(os.environ, BENCH_DATABASE=url, BENCH_ROWS=str(arguments.rows),
                               BENCH_LOOKUPS=str(arguments.lookups))
            output = subprocess.run([program], env=environment, check=True, capture_output=True,
                                    text=True).stdout
            for line in output.strip().splitlines():
                name, _count, _seconds, per = line.split("\t")
                if name not in names:
                    names.append(name)
                results.setdefault((kind, name), []).append(float(per))
    width = max(len(name) for name in names)
    print(f"microseconds per call, median of {arguments.runs} runs, "
          f"{arguments.rows} accounts, {arguments.lookups} lookups\n")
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
