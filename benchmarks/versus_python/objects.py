# Objects: make 300,000 small objects, copy them with changes, and walk a
# point 2 million steps, one new object per step.
from dataclasses import dataclass, replace


@dataclass(frozen=True, slots=True)
class Point:
    x: int
    y: int
    label: str


points = [Point(n, n * 2, f"point {n}") for n in range(300000)]
copies = [replace(point, x=point.x + 1) for point in points]
walked = Point(0, 0, "start")
for step in range(2000000):
    walked = replace(walked, x=walked.x + step, y=walked.y - step)
print(sum(p.x + p.y + len(p.label) for p in points) + sum(p.x + p.y + len(p.label) for p in copies))
print(walked.x + walked.y)
