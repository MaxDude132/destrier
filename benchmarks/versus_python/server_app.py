"""The web server benchmark's app written with FastAPI, for comparison with
benchmarks/server/app.mur: the same routes, the same SQLite table.

Run by versus_python/server.py with uvicorn (uvloop, httptools).
"""

import os
import sqlite3
import threading

from fastapi import FastAPI, HTTPException, Request, WebSocket, WebSocketDisconnect
from fastapi.responses import PlainTextResponse
from pydantic import BaseModel

app = FastAPI(title="Bench")
DATABASE = os.environ.get("BENCH_DATABASE", "bench.db")
local = threading.local()


def connection():
    # sqlite3 connections belong to one thread; FastAPI runs plain `def`
    # handlers on a thread pool, so each thread opens its own.
    if not hasattr(local, "database"):
        local.database = sqlite3.connect(DATABASE)
    return local.database


class Greeting(BaseModel):
    message: str
    count: int
    tags: list[str]


class Item(BaseModel):
    id: int
    name: str
    price: float
    stock: int


class Upload(BaseModel):
    name: str
    lines: list[str]


class Received(BaseModel):
    name: str
    lines: int
    characters: int


@app.get("/json")
async def json() -> Greeting:
    return Greeting(message="Hello, world!", count=3, tags=["fast", "small", "json"])


@app.get("/items/{id}")
def item(id: int) -> Item:
    row = connection().execute("SELECT id, name, price, stock FROM item WHERE id = ?", (id,)).fetchone()
    if row is None:
        raise HTTPException(404, f"no item {id}")
    return Item(id=row[0], name=row[1], price=row[2], stock=row[3])


@app.post("/upload")
async def upload(body: Upload) -> Received:
    return Received(name=body.name, lines=len(body.lines), characters=sum(map(len, body.lines)))


@app.websocket("/echo")
async def echo_socket(socket: WebSocket):
    await socket.accept()
    try:
        while True:
            await socket.send_text(await socket.receive_text())
    except WebSocketDisconnect:
        pass


@app.post("/echo", response_class=PlainTextResponse)
async def echo(request: Request) -> str:
    return (await request.body()).decode()


def fill(path):
    database = sqlite3.connect(path)
    database.execute("PRAGMA journal_mode=WAL")
    database.execute(
        "CREATE TABLE IF NOT EXISTS item (id INTEGER PRIMARY KEY, name TEXT NOT NULL,"
        " price REAL NOT NULL, stock INTEGER NOT NULL)"
    )
    if database.execute("SELECT COUNT(*) FROM item").fetchone()[0] == 0:
        with database:
            for n in range(1, 1001):
                database.execute(
                    "INSERT INTO item (name, price, stock) VALUES (?, ?, ?)", (f"item {n}", n / 4.0, n % 17)
                )
    database.close()
