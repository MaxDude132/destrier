"""Class keys: count 500,000 points among 20,000 distinct ones, then read the
counts back. The key is a frozen dataclass (hashed, compared by its fields)."""

from dataclasses import dataclass


@dataclass(frozen=True)
class Point:
    x: int
    y: int


def point(n):
    m = n * 7919 % 20000
    return Point(m // 100, m % 100)


counts = {}
for n in range(500000):
    key = point(n)
    counts[key] = counts.get(key, 0) + 1
print(len(counts))
print(sum(counts.get(point(n), 0) for n in range(500000)))
