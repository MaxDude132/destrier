# JSON: write 2,000 orders of 20 items each as JSON text, read it back into
# classes and as plain JSON values, and write it again. Python's json module
# reads into dicts, so reading into classes is done by hand, as a program
# that wants typed objects would do it.
import json
from dataclasses import asdict, dataclass


@dataclass
class Item:
    id: int
    name: str
    price: float
    tags: list


@dataclass
class Order:
    customer: str
    items: list


def item(n):
    return Item(n, f"item number {n}", n * 1.25 + 0.1, [f"tag{n % 10}", f"group{n % 3}"])


def order(n):
    return Order(f"customer {n}", [item(n * 20 + k) for k in range(20)])


def read_order(value):
    return Order(value["customer"], [Item(**entry) for entry in value["items"]])


orders = [order(n) for n in range(2000)]
text = json.dumps([asdict(o) for o in orders], separators=(",", ":"))
back = [read_order(value) for value in json.loads(text)]
value = json.loads(text)
again = json.dumps([asdict(o) for o in back], separators=(",", ":"))
print(len(text) + sum(len(o.items) for o in back) + len(again))
print(value[1999]["items"][19]["name"])
