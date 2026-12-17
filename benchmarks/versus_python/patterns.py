"""Patterns and hashes: 200,000 log lines searched with two regular
expressions, then each line's SHA-256."""

import hashlib
import re

paid = re.compile(r"user(\d+)@example\.com paid (\d+) EUR")
sevens = re.compile(r"user\d*7@")

lines = [f"2026-12-{n % 28 + 1} user{n}@example.com paid {n % 997} EUR" for n in range(200000)]
total = 0
for line in lines:
    found = paid.search(line)
    total += int(found.group(2)) if found else 0
print(total)
print(sum(1 for line in lines if sevens.search(line)))
hashes = [hashlib.sha256(line.encode()).hexdigest() for line in lines]
print(sum(1 for value in hashes if value.startswith("0")))
print(hashes[7])
