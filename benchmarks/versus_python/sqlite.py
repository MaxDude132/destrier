# SQLite: add 20,000 rows in one transaction, read each back by key, then
# run 200 filtered counts and one sorted read of every row. Plain sqlite3
# with rows read into a small class, the way an ORM-less program does it.
import sqlite3
from dataclasses import dataclass


@dataclass
class Item:
    id: int
    name: str
    price: float
    stock: int


database = sqlite3.connect(":memory:")
database.execute(
    "CREATE TABLE item (id INTEGER PRIMARY KEY, name TEXT NOT NULL,"
    " price REAL NOT NULL, stock INTEGER NOT NULL)"
)
with database:
    for n in range(1, 20001):
        database.execute(
            "INSERT INTO item (name, price, stock) VALUES (?, ?, ?)", (f"item {n}", n / 4.0, n % 17)
        )

stocks = []
for id in range(1, 20001):
    row = database.execute("SELECT id, name, price, stock FROM item WHERE id = ?", (id,)).fetchone()
    stocks.append(Item(*row).stock)
counts = [
    database.execute(
        "SELECT COUNT(*) FROM item WHERE stock = ? AND price > 100.0", (level % 17,)
    ).fetchone()[0]
    for level in range(200)
]
ordered = [
    Item(*row)
    for row in database.execute(
        "SELECT id, name, price, stock FROM item WHERE stock > 3 ORDER BY price DESC"
    )
]
print(sum(stocks))
print(sum(counts))
print(len(ordered))
print(sum(item.price for item in ordered))
