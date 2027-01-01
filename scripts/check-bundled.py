#!/usr/bin/env python3
"""Says which of the C libraries in runtime/bundled.txt have a newer version.

    scripts/check-bundled.py

Needs git and the network. Exits with 1 when one does: read what changed, then
update the library and its line, or write the version in the line's last column
when there is no need to.
"""

import fnmatch
import pathlib
import re
import subprocess
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parent.parent


def numbers(version):
    return tuple(int(part) for part in version.split("."))


def newest_tag(repository, pattern):
    """The highest version among the tags, betas and the like left out."""
    listed = subprocess.run(
        ["git", "ls-remote", "--tags", "--refs", repository],
        capture_output=True, text=True, check=True,
    ).stdout
    found = []
    for line in listed.splitlines():
        tag = line.split("refs/tags/")[-1]
        version = re.fullmatch(r"[a-z-]*(\d+(?:\.\d+)+)", tag)
        if version and fnmatch.fnmatch(tag, pattern):
            found.append(version.group(1))
    return max(found, key=numbers)


def header_version(repository, path):
    """The version the first line of a file says: `stb_image - v2.34 - ...`."""
    with tempfile.TemporaryDirectory() as folder:
        subprocess.run(
            ["git", "clone", "--quiet", "--depth", "1", repository, folder], check=True
        )
        first = (pathlib.Path(folder) / path).read_text(errors="replace").splitlines()[0]
    return re.search(r"v(\d+(?:\.\d+)+)", first).group(1)


def main():
    behind = 0
    for line in (ROOT / "runtime/bundled.txt").read_text().splitlines():
        if not line.strip() or line.startswith("#"):
            continue
        name, version, repository, where, *seen = line.split()
        if where.startswith("header:"):
            newest = header_version(repository, where.removeprefix("header:"))
        else:
            newest = newest_tag(repository, where)
        known = max([version, *seen], key=numbers)
        if numbers(newest) > numbers(known):
            print(f"{name}: {version} here, {newest} is out ({repository})")
            behind += 1
        else:
            print(f"{name}: {version}, nothing newer to look at")
    return 1 if behind else 0


if __name__ == "__main__":
    sys.exit(main())
