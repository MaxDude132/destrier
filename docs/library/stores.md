# Stores: shared state in memory

Values never change in Destrier, so nothing a request handler makes can outlive the request by itself: a page cache, a visit counter or the latest prices fetched from another service need somewhere to live. A database works, but is a lot for a counter. A **store** keeps values of one type by text key, in the program's memory, shared by everything that runs: every request of a server, every part of a script.

```destrier
store Visits: Int

fun bump(count: Int?) -> Int {
    (count ?? 0) + 1
}

Visits.put("home", 41)
print(Visits.change("home", bump))
print(Visits.get("home") ?? 0)
print(Visits.get("about") ?? 0)
Visits.forget("home")
print(Visits.get("home") ?? 0)
```

```text output
42
42
0
0
```

A store is declared at the top level of any file, like a database: `store Name: Type`, with settings in parentheses after the type. Other files import it by name (`from cache import Visits`), and `private store` keeps it to its file. Its values may be of any type: numbers, text, lists, maps, your own classes.

| Function | What it does |
| --- | --- |
| `Name.get(key: String) -> T?` | The value under `key`, or `none`. |
| `Name.put(key: String, value: T, expires: Duration? = none)` | Keeps `value` under `key`, in place of what was there. With `expires`, the key is gone once that much time has passed. |
| `Name.change(key: String, step: (T?) -> T, expires: Duration? = none) -> T` | Keeps `step(current value)` under `key`, and gives it. Nothing can come between the read and the write: two requests bumping a counter at once both count. Without `expires`, the key keeps the expiry it had. |
| `Name.forget(key: String)` | Removes the key. |

## Limits and expiry

A cache keyed by what visitors ask for could grow without end. `limit` sets the most keys a store keeps: once full, the key used least recently (read or written) is dropped to make room. A store has no limit unless given one, so a counter never loses keys silently.

```destrier
from time import Duration

class Page {
    title: String
}

store Pages: Page (limit = 2)
store Prices: Float

fun title(key: String) -> String {
    page = Pages.get(key)
    page ? page.title : "gone"
}

Pages.put("a", Page("Home"))
Pages.put("b", Page("Blog"))
print(title("a"))
Pages.put("c", Page("Shop"))
print("{title("a")}, {title("b")}, {title("c")}")

Prices.put("lamp", 25.0, expires = Duration.of_minutes(5))
print(Prices.get("lamp") ?? 0.0)
```

```text output
Home
Home, gone, Shop
25.0
```

`limit` is a whole number written in the declaration. Expired keys count as absent at once, and their memory is given back as the store is used.

## In request handlers

Every request handler of a server runs as an [atomic block](../tutorial.md#atomic-blocks), and store writes take part in it like database writes: they are held while the handler runs (its own reads see them), and made only when it succeeds. A handler that fails or panics leaves every store as it found it.

```destrier check
from server import Server

app = Server(title = "Counter")

store Visits: Int

class Closed {
    message: String

    fun status() -> Int {
        503
    }
}

fun bump(count: Int?) -> Int {
    (count ?? 0) + 1
}

@app.post("/pages/{page}/visit")
fun visit(page: String) -> Int ! Closed {
    total = Visits.change(page, bump)
    if page == "closed" { fail Closed("not counted") }
    total
}

@app.get("/pages/{page}/visits")
fun visits(page: String) -> Int {
    Visits.get(page) ?? 0
}

app.serve(port = 8000)!
```

Requests run at the same time. When a handler succeeds, it checks that every key it read still holds what it read; if another request wrote one of them in between, the handler runs again from the start, as it does when its database transaction conflicts. So `change` inside a handler never loses an update, and a handler always acts on values that were current together. A handler that ran again because of the stores runs alone on its next try: it waits for the others writing to stores to finish, and no other request's store writes are made until it ends. So however many requests change the same key at once (a counter every request bumps), each gets through, on its second try at most.

Outside an atomic block, `put` and `forget` happen at once, and `change` tries again by itself when another write came first.

## Effects

Each store is a target of its own (see [effects](../language/effects.md)): reads of one store may run together, and a write waits for the reads and writes of that store written before it. Two stores are two targets, so work on one never waits for the other.

## What a store is not

A store lives in the memory of one process. It is empty when the program starts, gone when it stops, and two server processes (two machines, or a server and a script) each have their own. Keep what must last in a [database](sql.md); keep in a store what can be rebuilt: caches, counters for this run, the latest copy of something fetched. A store shared by several processes is kept in Redis: `store Visits: Int on redis(url)` has the same functions (see [Redis](redis.md#stores-kept-in-redis)).
