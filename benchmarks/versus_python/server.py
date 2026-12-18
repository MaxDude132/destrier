#!/usr/bin/env python3
"""Puts the same load on the Destrier benchmark app (benchmarks/server/app.dst),
on the same app written with FastAPI (server_app.py) and on the same app
written with axum in Rust (rust/src/bin/server.rs).

    python3 benchmarks/versus_python/server.py [--python PYTHON] [--workers 1,2]
        [--no-rust] [--seconds S] [--runs N] [scenario ...]

PYTHON must have fastapi, uvicorn, uvloop and httptools installed. Each
FastAPI worker count in --workers is its own row (uvicorn --workers N: N
processes; --workers '' leaves FastAPI out). The Rust app is built with
`cargo build --release` in rust/ and runs one tokio worker per core;
--no-rust leaves it out. Scenarios are those of benchmarks/server/run.py; prints the run
with the median rate of N runs. Linux only.
"""

import argparse
import os
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(os.path.dirname(HERE), "server"))
import run as server  # noqa: E402


def measure(load, port, app, names, bodies, seconds, runs):
    rows = {}
    for name in names:
        kind, connections, *rest = server.SCENARIOS[name][1]
        rest = [bodies.get(part, part) for part in rest]
        command = [load, kind, "127.0.0.1", str(port), connections, str(seconds)]
        results = []
        for _ in range(runs):
            done = subprocess.run(command + rest, capture_output=True, text=True)
            if done.returncode != 0:
                sys.exit(f"{name}: {done.stderr.strip()}")
            results.append([float(part) for part in done.stdout.split()])
            if app.poll() is not None:
                sys.exit(f"{name}: the app stopped")
        results.sort(key=lambda result: result[0])
        rows[name] = results[len(results) // 2]
    return rows


def serve(command, folder, port, environment):
    app = subprocess.Popen(
        command,
        cwd=folder,
        env=dict(os.environ, PORT=str(port), **environment),
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    server.wait_for(port, app)
    return app


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--seconds", type=float, default=5)
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--workers", default="1,2")
    parser.add_argument("--python", default=sys.executable)
    parser.add_argument("--dst", default=os.path.join(server.ROOT, "target", "release", "dst"))
    parser.add_argument("--no-rust", action="store_true", help="leave out the Rust (axum) app")
    parser.add_argument("names", nargs="*")
    arguments = parser.parse_args()
    names = arguments.names or list(server.SCENARIOS)
    if not arguments.no_rust:
        subprocess.run(["cargo", "build", "--release", "--quiet", "--bin", "server"],
                       cwd=os.path.join(HERE, "rust"), check=True)
    with tempfile.TemporaryDirectory() as folder:
        subprocess.run(
            [arguments.dst, "build", os.path.join(server.HERE, "app.dst")], cwd=folder, check=True
        )
        load = os.path.join(folder, "load")
        subprocess.run(
            ["cc", "-O2", "-pthread", "-o", load, os.path.join(server.HERE, "load.c")], check=True
        )
        bodies = server.write_bodies(folder)
        apps = [("destrier", [os.path.join(folder, "app")], {})]
        for workers in filter(None, arguments.workers.split(",")):
            command = [arguments.python, "-c",
                       "import sys, os; sys.path.insert(0, sys.argv[1]);"
                       " import server_app, uvicorn; server_app.fill('bench.db');"
                       " uvicorn.run('server_app:app', port=int(os.environ['PORT']),"
                       " workers=int(sys.argv[2]), log_level='warning', access_log=False,"
                       " loop='uvloop', http='httptools')",
                       HERE, workers]
            apps.append((f"fastapi x{workers}", command, {"PYTHONPATH": HERE}))
        if not arguments.no_rust:
            apps.append(("rust axum", [os.path.join(HERE, "rust", "target", "release", "server")], {}))
        print(
            f"{'app':<12} {'scenario':<12} {'per s':>9} {'p50 ms':>8} {'p99 ms':>8} {'errors':>6}"
        )
        for label, command, environment in apps:
            port = server.free_port()
            app = serve(command, folder, port, environment)
            try:
                rows = measure(load, port, app, names, bodies, arguments.seconds, arguments.runs)
            finally:
                app.terminate()
                app.wait()
            for name, (rate, p50, _, p99, _, errors) in rows.items():
                print(
                    f"{label:<12} {name:<12} {rate:>9.0f} {p50:>8.2f} {p99:>8.2f} {errors:>6.0f}",
                    flush=True,
                )


if __name__ == "__main__":
    main()
