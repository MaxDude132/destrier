#!/usr/bin/env python3
"""Builds the web server benchmark's app and puts load on it.

    python3 benchmarks/server/run.py [--seconds S] [--runs N] [name ...]

Builds app.mur with the release `mur` (run `cargo build --release` first)
and load.c with `cc`, starts the app on a free port, and runs each scenario
below against it with keep-alive connections. Prints requests (or websocket
messages) per second, latency percentiles in milliseconds and errors: the
run with the median rate of N runs. Linux only (load.c uses epoll).
"""

import argparse
import os
import socket
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))

# name: (what it stresses, load arguments after host and port)
SCENARIOS = {
    "json": ("GET /json, a small object, 64 connections", ["http", "64", "GET", "/json"]),
    "database": (
        "GET /items/{id}, a SQLite row by key, 64 connections",
        ["http", "64", "GET", "/items/{n}"],
    ),
    "connections": (
        "GET /json on 1,000 keep-alive connections",
        ["http", "1000", "GET", "/json"],
    ),
    "websocket": (
        "websocket echo of 32-character messages, 64 sockets",
        ["websocket", "64", "/echo", "32"],
    ),
    "body_text": (
        "POST /echo, a 1 MB text body sent back, 16 connections",
        ["http", "16", "POST", "/echo", "{text}", "text/plain"],
    ),
    "body_json": (
        "POST /upload, a 1 MB JSON body decoded into a class, 16 connections",
        ["http", "16", "POST", "/upload", "{json}", "application/json"],
    ),
}


def free_port():
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


def wait_for(port, process):
    for _ in range(200):
        if process.poll() is not None:
            sys.exit("the app stopped before it listened")
        try:
            socket.create_connection(("127.0.0.1", port), timeout=0.1).close()
            return
        except OSError:
            time.sleep(0.05)
    sys.exit("the app did not listen")


def write_bodies(folder):
    line = "abcdefghijklmnopqrstuvwxyz" * 3 + "0123456789" * 2  # 98 characters
    text = os.path.join(folder, "body.txt")
    with open(text, "w") as out:
        out.write((line + "\n") * 10_500)  # about 1 MB
    json_body = os.path.join(folder, "body.json")
    with open(json_body, "w") as out:
        lines = ",".join(f'"{line}"' for _ in range(10_000))
        out.write(f'{{"name":"bench","lines":[{lines}]}}')  # about 1 MB
    return {"{text}": text, "{json}": json_body}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--seconds", type=float, default=5)
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--mur", default=os.path.join(ROOT, "target", "release", "mur"))
    parser.add_argument("names", nargs="*")
    arguments = parser.parse_args()
    names = arguments.names or list(SCENARIOS)
    for name in names:
        if name not in SCENARIOS:
            sys.exit(f"no scenario {name}; there are {', '.join(SCENARIOS)}")
    with tempfile.TemporaryDirectory() as folder:
        subprocess.run([arguments.mur, "build", os.path.join(HERE, "app.mur")], cwd=folder, check=True)
        load = os.path.join(folder, "load")
        subprocess.run(
            ["cc", "-O2", "-pthread", "-o", load, os.path.join(HERE, "load.c")], check=True
        )
        bodies = write_bodies(folder)
        port = free_port()
        # The app logs each request on standard error; the log goes nowhere.
        app = subprocess.Popen(
            [os.path.join(folder, "app")],
            cwd=folder,
            env=dict(os.environ, PORT=str(port)),
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        try:
            wait_for(port, app)
            print(
                f"{'scenario':<12} {'per s':>9} {'p50 ms':>8} {'p90 ms':>8} {'p99 ms':>8}"
                f" {'max ms':>8} {'errors':>6}"
            )
            for name in names:
                kind, connections, *rest = SCENARIOS[name][1]
                rest = [bodies.get(part, part) for part in rest]
                command = [load, kind, "127.0.0.1", str(port), connections, str(arguments.seconds)]
                results = []
                for _ in range(arguments.runs):
                    done = subprocess.run(command + rest, capture_output=True, text=True)
                    if done.returncode != 0:
                        sys.exit(f"{name}: {done.stderr.strip()}")
                    results.append([float(part) for part in done.stdout.split()])
                    if app.poll() is not None:
                        sys.exit(f"{name}: the app stopped")
                results.sort(key=lambda result: result[0])
                rate, p50, p90, p99, most, errors = results[len(results) // 2]
                print(
                    f"{name:<12} {rate:>9.0f} {p50:>8.2f} {p90:>8.2f} {p99:>8.2f}"
                    f" {most:>8.1f} {errors:>6.0f}",
                    flush=True,
                )
        finally:
            app.terminate()
            app.wait()


if __name__ == "__main__":
    main()
