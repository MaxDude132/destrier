#!/usr/bin/env python3
"""Builds the web server benchmark's app and puts load on it.

    python3 benchmarks/server/run.py [--seconds S] [--runs N] [name ...]

Builds app.dst with the release `dst` (run `cargo build --release` first)
and load.c with `cc`, starts the app on a free port, and runs each scenario
below against it with keep-alive connections. Prints requests (or websocket
messages) per second, latency percentiles in milliseconds, errors, and the
app's CPU time per request in microseconds (from /proc: the load client
shares the machine, so the rate also depends on how the two share the
cores): the run with the median rate of N runs. Linux only (load.c uses epoll).

The `idle` scenario first opens 10,000 connections that send nothing and
stay open, then prints the server's threads and memory (from /proc) under
the table.
"""

import argparse
import os
import resource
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
    "store": (
        "GET /visit, a counter in a store shared by every request, 64 connections",
        ["http", "64", "GET", "/visit"],
    ),
    "references": (
        "GET /sales/{id}, 20 SQLite rows and the rows they reference, 64 connections",
        ["http", "64", "GET", "/sales/{n}"],
    ),
    "connections": (
        "GET /json on 1,000 keep-alive connections",
        ["http", "1000", "GET", "/json"],
    ),
    "websocket": (
        "websocket echo of 32-character messages, 64 sockets",
        ["websocket", "64", "/echo", "32"],
    ),
    "idle": (
        "GET /json, 64 connections, while 10,000 more stay open and quiet",
        ["http", "64", "GET", "/json"],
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


IDLE_CONNECTIONS = 10_000


def open_quiet(port):
    """Opens IDLE_CONNECTIONS connections to the app that send nothing."""
    soft, hard = resource.getrlimit(resource.RLIMIT_NOFILE)
    wanted = IDLE_CONNECTIONS + 1024
    if soft < wanted:
        resource.setrlimit(resource.RLIMIT_NOFILE, (min(wanted, hard), hard))
    quiet = []
    for _ in range(IDLE_CONNECTIONS):
        quiet.append(socket.create_connection(("127.0.0.1", port)))
    time.sleep(1)  # the server takes them in
    return quiet


def server_use(process):
    """The app's threads and resident memory in MB, from /proc."""
    with open(f"/proc/{process.pid}/status") as status:
        fields = dict(line.split(":", 1) for line in status if ":" in line)
    threads = int(fields["Threads"].strip())
    memory = int(fields["VmRSS"].split()[0]) / 1024
    return threads, memory


def server_cpu(process):
    """The app's CPU time so far, in seconds, from /proc."""
    with open(f"/proc/{process.pid}/stat") as stat:
        fields = stat.read().rsplit(")", 1)[1].split()
    return (int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK")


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
    parser.add_argument("--dst", default=os.path.join(ROOT, "target", "release", "dst"))
    parser.add_argument("names", nargs="*")
    arguments = parser.parse_args()
    names = arguments.names or list(SCENARIOS)
    for name in names:
        if name not in SCENARIOS:
            sys.exit(f"no scenario {name}; there are {', '.join(SCENARIOS)}")
    with tempfile.TemporaryDirectory() as folder:
        subprocess.run([arguments.dst, "build", os.path.join(HERE, "app.dst")], cwd=folder, check=True)
        load = os.path.join(folder, "load")
        subprocess.run(
            ["cc", "-O2", "-pthread", "-o", load, os.path.join(HERE, "load.c")], check=True
        )
        bodies = write_bodies(folder)
        port = free_port()
        # The app logs each request on standard error; the log goes nowhere.
        # The app may need a socket for each quiet connection.
        def more_files():
            soft, hard = resource.getrlimit(resource.RLIMIT_NOFILE)
            resource.setrlimit(resource.RLIMIT_NOFILE, (min(IDLE_CONNECTIONS + 4096, hard), hard))

        app = subprocess.Popen(
            [os.path.join(folder, "app")],
            preexec_fn=more_files,
            cwd=folder,
            env=dict(os.environ, PORT=str(port)),
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        try:
            wait_for(port, app)
            print(
                f"{'scenario':<12} {'per s':>9} {'p50 ms':>8} {'p90 ms':>8} {'p99 ms':>8}"
                f" {'max ms':>8} {'errors':>6} {'cpu us':>7}"
            )
            notes = []
            for name in names:
                quiet = open_quiet(port) if name == "idle" else []
                if quiet:
                    threads, memory = server_use(app)
                    notes.append(
                        f"idle: with {IDLE_CONNECTIONS:,} quiet connections open, the app had"
                        f" {threads} threads and {memory:.0f} MB resident"
                    )
                kind, connections, *rest = SCENARIOS[name][1]
                rest = [bodies.get(part, part) for part in rest]
                command = [load, kind, "127.0.0.1", str(port), connections, str(arguments.seconds)]
                results = []
                for _ in range(arguments.runs):
                    cpu = server_cpu(app)
                    done = subprocess.run(command + rest, capture_output=True, text=True)
                    cpu = server_cpu(app) - cpu
                    if done.returncode != 0:
                        sys.exit(f"{name}: {done.stderr.strip()}")
                    result = [float(part) for part in done.stdout.split()]
                    count = result[0] * arguments.seconds
                    results.append(result + [cpu * 1e6 / count if count else 0.0])
                    if app.poll() is not None:
                        sys.exit(f"{name}: the app stopped")
                results.sort(key=lambda result: result[0])
                rate, p50, p90, p99, most, errors, cpu = results[len(results) // 2]
                print(
                    f"{name:<12} {rate:>9.0f} {p50:>8.2f} {p90:>8.2f} {p99:>8.2f}"
                    f" {most:>8.1f} {errors:>6.0f} {cpu:>7.1f}",
                    flush=True,
                )
                for connection in quiet:
                    connection.close()
            for note in notes:
                print(note)
        finally:
            app.terminate()
            app.wait()


if __name__ == "__main__":
    main()
