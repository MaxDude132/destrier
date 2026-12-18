#!/usr/bin/env python3
"""Pages rendered per request, measured like a site's report: wrk at 1, 10
and 50 connections on each page and on the JSON call they make, memory
idle and at its peak (the server and the programs it started), and the
time from start to the first answer.

Needs wrk, a Postgres the site can reach (BENCH_DATABASE, by default
postgres://bench:bench@localhost/bench), and a dst built with
`cargo build --release`. Compare two compilers in the same run:

    python3 benchmarks/pages/run.py --dst /path/to/old/dst --dst target/release/dst
"""

import argparse
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
PAGES = ["/en/", "/en/projects/", "/en/blog/", "/en/blog/first-post/"]
API = "/api/home?lang=en"


def memory(pid):
    """Resident kilobytes of `pid` and the programs it started."""
    total = 0
    for entry in os.listdir("/proc"):
        if not entry.isdigit():
            continue
        try:
            with open(f"/proc/{entry}/stat") as stat:
                fields = stat.read().rsplit(")", 1)[1].split()
            if int(entry) != pid and int(fields[1]) != pid:
                continue
            with open(f"/proc/{entry}/status") as status:
                for line in status:
                    if line.startswith("VmRSS:"):
                        total += int(line.split()[1])
        except (OSError, IndexError, ValueError):
            pass
    return total


def get(path, html=True):
    request = urllib.request.Request("http://127.0.0.1:8000" + path)
    if html:
        request.add_header("accept", "text/html")
    try:
        with urllib.request.urlopen(request, timeout=10) as answer:
            return answer.status, answer.read()
    except urllib.error.HTTPError as error:
        return error.code, error.read()


def wrk(path, connections, seconds, html):
    command = ["wrk", "-t", "1" if connections == 1 else "2", "-c", str(connections),
               "-d", f"{seconds}s", "--latency"]
    if html:
        command += ["-H", "accept: text/html"]
    out = subprocess.run(command + ["http://127.0.0.1:8000" + path], capture_output=True,
                         text=True).stdout
    rate = latency = None
    found = {}
    for line in out.splitlines():
        parts = line.split()
        if line.startswith("Requests/sec:"):
            rate = float(parts[1])
        if len(parts) == 2 and parts[0] in ("50%", "90%", "99%"):
            found[parts[0]] = parts[1]
        if "Non-2xx" in line or "Socket errors" in line:
            found["errors"] = line.strip()
    latency = f"{found.get('50%')} / {found.get('90%')} / {found.get('99%')}"
    return rate, latency, found.get("errors", "")


def wait_free():
    for _ in range(80):
        try:
            urllib.request.urlopen("http://127.0.0.1:8000/", timeout=0.2)
        except urllib.error.HTTPError:
            pass
        except OSError:
            return
        time.sleep(0.25)
    sys.exit("port 8000 stays in use")


def measure(dst, seconds, label):
    work = tempfile.mkdtemp(prefix="destrier-pages-")
    shutil.copy(os.path.join(HERE, "site.dst"), work)
    shutil.copytree(os.path.join(HERE, "web"), os.path.join(work, "web"))
    cache = os.path.join(work, "cache")
    started = time.time()
    built = subprocess.run([dst, "build", "site.dst"], cwd=work, capture_output=True, text=True,
                           env=dict(os.environ, DESTRIER_CACHE=cache))
    if built.returncode != 0:
        sys.exit(built.stderr)
    build_seconds = time.time() - started
    wait_free()
    started = time.time()
    server = subprocess.Popen(["./site"], cwd=work, stdout=subprocess.DEVNULL,
                              stderr=subprocess.DEVNULL)
    while True:
        try:
            urllib.request.urlopen("http://127.0.0.1:8000" + API, timeout=1)
            break
        except OSError:
            if time.time() - started > 10:
                sys.exit("the site did not start")
            time.sleep(0.005)
    first_answer = time.time() - started
    idle = memory(server.pid)
    urllib.request.urlopen(urllib.request.Request("http://127.0.0.1:8000/api/seed", data=b"",
                                                  method="POST"))
    pages = {path: get(path)[1] for path in PAGES}
    results = {"label": label, "build": build_seconds, "first": first_answer, "idle": idle,
               "pages": pages, "rows": []}
    peak = [0]
    sampling = [False]

    def sample():
        while sampling[0]:
            peak[0] = max(peak[0], memory(server.pid))
            time.sleep(0.25)

    for path in PAGES + [API]:
        html = path != API
        wrk(path, 10, 2, html)  # warm-up
        for connections in (1, 10, 50):
            if connections == 50 and html:
                sampling[0] = True
                watcher = threading.Thread(target=sample)
                watcher.start()
            rate, latency, errors = wrk(path, connections, seconds, html)
            if sampling[0]:
                sampling[0] = False
                watcher.join()
            results["rows"].append((path, connections, rate, latency, errors))
            print(f"{label:>8} {path:<24} {connections:>3} conn {rate:>9.0f} req/s  "
                  f"p50/p90/p99 {latency} {errors}", flush=True)
    results["peak"] = peak[0]
    results["after"] = memory(server.pid)
    server.terminate()
    server.wait()
    shutil.rmtree(work, ignore_errors=True)
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--dst", action="append",
                        help="a dst to measure (repeat to compare; default target/release/dst)")
    parser.add_argument("--seconds", type=int, default=8, help="seconds per level")
    arguments = parser.parse_args()
    compilers = arguments.dst or [os.path.join(ROOT, "target/release/dst")]
    runs = [measure(os.path.abspath(dst), arguments.seconds, f"dst {index + 1}")
            for index, dst in enumerate(compilers)]
    print()
    header = "| Page | Conn. | " + " | ".join(
        f"{run['label']} req/s | {run['label']} p50 / p90 / p99" for run in runs) + " |"
    print(header)
    print("|" + " --- |" * (2 + 2 * len(runs)))
    for index, row in enumerate(runs[0]["rows"]):
        cells = [row[0] if row[1] == 1 else "", str(row[1])]
        for run in runs:
            other = run["rows"][index]
            cells += [f"{other[2]:.0f}", other[3]]
        print("| " + " | ".join(cells) + " |")
    print()
    print("| | " + " | ".join(run["label"] for run in runs) + " |")
    print("|" + " --- |" * (1 + len(runs)))
    for name, key, unit in (("Memory idle", "idle", "MB"),
                            ("Peak memory under load (server + renderers)", "peak", "MB"),
                            ("Memory after the load", "after", "MB"),
                            ("Start to first answer", "first", "s"),
                            ("Build from an empty cache", "build", "s")):
        values = [f"{run[key] / 1024:.1f} MB" if unit == "MB" else f"{run[key]:.2f} s"
                  for run in runs]
        print(f"| {name} | " + " | ".join(values) + " |")
    if len(runs) > 1:
        same = all(run["pages"] == runs[0]["pages"] for run in runs)
        print()
        print("Pages: the same bytes" if same else "Pages: DIFFERENT bytes")


if __name__ == "__main__":
    main()
