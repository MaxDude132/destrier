# Redis

A [store](stores.md) lives in the memory of one process. When several server processes (or a server and a worker) must share counters, queues, sessions or messages, keep them in [Redis](https://redis.io). The `redis` module does it three ways:

- **Tables**: `database Cache on redis(url) { table ... }` keeps tables in Redis, with the functions tables have on every [database](sql.md) (see [Tables on Redis](#tables-on-redis)).
- **Declared keys**: the same database lists the keys a program uses, each with its kind and the type of its values, beside its tables.
- **Stores kept in Redis**: `store Sessions: Session on redis(url)` is a store with the same functions, shared by every process.

The client is part of the runtime: it speaks Redis's protocol itself, over TLS for `rediss://` URLs, with no library to install. Values are kept as [JSON](json.md), so any type works: numbers, text, lists, maps, your own classes.

```destrier check
from redis import redis, RedisError
from system import environment

class Message {
    text: String
    sender: String
}

database Cache on redis(environment("REDIS_URL") ?? "redis://localhost:6379") {
    counter Visits(page: String)
    list Inbox(user: Int): Message
    set Online: String
    channel News: String
}

fun visit(page: String, user: Int) -> Int ! RedisError {
    Online.add("user {user}")!
    Inbox(user).push(Message("welcome", "site"))!
    News.publish("{user} visited {page}")!
    Visits(page).add()!
}
```

## Declaring keys

```text
database Name on redis(url) {
    kind Key: Type
    kind Family(parameter: Type, ...): Type
}
```

`redis(url)` takes a URL `redis://[user:password@]host[:port][/database]`, or `rediss://` for TLS. The URL may also carry `?ssl-ca=roots.pem` (a file of root certificates; the system's otherwise), `ssl-mode=insecure` (TLS without checking the certificate, for tests) and `timeout=5` (seconds to wait for an answer, 30 by default). A password alone is written `redis://:secret@host`.

Each key becomes a class of the program, named like the key, which other files import by name (`from cache import Inbox`). The block's own name is a class too, with `run` (see [other commands](#other-commands)).

A key **without parameters** is one Redis key, named like the declaration: `Online` is the key `Online`, and its functions need no object, `Online.add(...)`. A key **with parameters** stands for a family of keys, one for each argument: `Inbox(5)` is the key `Inbox:5`, `Visits("/about")` the key `Visits:/about`. The arguments are written into the name as text, so give the parameters types whose text tells them apart (`Int`, `String`, an enum).

Every function can fail with a `RedisError` (no connection, a refused sign-in, an error reply, or a value that is not of its key's type), whose `status()` is 503 when a server handler fails with it.

| Kind | Holds | Functions |
| --- | --- | --- |
| `value Key: T` | one value | `get() -> T?`, `put(value, expires: Duration? = none)` |
| `counter Key` | an `Int`, changed in place | `get() -> Int` (0 when absent), `add(step = 1) -> Int` (the new count), `put(value, expires: Duration? = none)` |
| `list Key: T` | items in order | `push(item)` at the end, `push_front(item)`, `pop() -> T?` from the front, `pop_back() -> T?`, `wait_pop(timeout: Duration) -> T?` (waits for an item, up to `timeout`), `items() -> List<T>`, `take(count) -> List<T>` from the front, `size() -> Int` |
| `set Key: T` | items without repeats | `add(item)`, `remove(item)`, `has(item) -> Bool`, `items() -> List<T>`, `size() -> Int` |
| `hash Key: T` | values by text field | `get(field) -> T?`, `put(field, value)`, `remove(field)`, `has(field) -> Bool`, `all() -> Map<String, T>`, `fields() -> List<String>`, `size() -> Int` |
| `sorted Key: T` | items without repeats, each with a `Float` score, in score order | `add(item, score)`, `increase(item, by) -> Float` (the new score), `score(item) -> Float?`, `rank(item) -> Int?` (0 for the lowest score), `lowest(count)`, `highest(count)` (`List<Pair<T, Float>>`), `between(low, high) -> List<T>` (scores from `low` to `high`), `remove(item)`, `size() -> Int` |
| `stream Key: T` | entries appended in order, each with an id | `add(item)`, `read(after = "0", count = 100) -> List<Pair<String, T>>` (the entries after the id `after`, with their ids), `follow(after = "$") -> Generator<Pair<String, T>>` (waits for each new entry), `read_group(group, consumer, count = 10, wait: Duration? = none)`, `acknowledge(group, id)`, `size() -> Int` (see [streams](#streams)) |
| `channel Key: T` | nothing: messages pass through | `publish(item)`, `listen() -> Generator<T>`, and [handlers](#channels) |

Every kind but `channel` also has `forget()` (deletes the key), `expire(after: Duration)` (the key is gone once that much time has passed) and `exists() -> Bool`. Each class has `redis_key()`, the key's name in Redis.

A `list` with `push` and `pop` is a queue: one process pushes jobs, others pop them. A worker waits for the next job with `wait_pop(timeout)`, which gives `none` when nothing came in time; it runs at once even inside an atomic block, like `run`.

A `sorted` key is a leaderboard or a schedule: `Leaders.increase("ana", 10.0)!` adds to a player's score, `Leaders.highest(10)!` gives the top ten with their scores.

### Streams

A `stream` keeps every entry added, in order, each under an id Redis gives (`"1700000000000-0"`, its time and a count). Unlike a channel's messages, entries wait for their readers: `read(after = id)` gives those after an entry already seen, and `follow()` waits for new ones, for as long as the program reads them, like a channel's `listen` (`follow(after = "0")` starts from the first entry).

Several workers share a stream's entries with a **consumer group**: `read_group("mailers", "worker-1")` gives each entry to one worker of the group only (the group is made on first use), and `acknowledge("mailers", id)` says an entry was handled. With `wait`, `read_group` waits up to that long for an entry when there is none.

```destrier check
from redis import redis, RedisError
from time import Duration

class Order {
    item: String
    count: Int
}

database Cache on redis("redis://localhost:6379") {
    stream Orders: Order
}

fun work() -> Unit ! RedisError {
    for order in Orders.read_group("kitchen", "cook-1", wait = Duration.of_seconds(5))! {
        print("{order.second.count} × {order.second.item}")
        Orders.acknowledge("kitchen", order.first)!
    }
}
```

## Tables on Redis

A database on Redis may hold tables, written as on any database, and its keys beside them:

```destrier check
from redis import redis
from sql import SqlError

database Shop on redis("redis://localhost:6379") {
    table Product {
        name: String unique
        price: Float
        stock: Int = 0
    }
    counter Views(product: Int)
}

fun cheap() -> List<Product> ! SqlError {
    Product.filter(Product.price < 10.0).order_by(Product.name).all()
}
```

Filters on a column use a set of ids that Redis keeps for each of its values (and a sorted set for numbers), so `Product.filter(Product.name == "lamp")` reads one set and one row. Atomic blocks watch what they read and write all at once when they end, running again when another client changed it. What differs from the SQL databases is listed under [Redis](sql.md#redis) in the `sql` module; raw SQL is not available, and `run` is.

## Channels

A message published on a channel reaches every program listening to it at that moment; nothing is kept for those that listen later. A program listens two ways.

A loop over `listen()` waits for each message, for as long as the program runs: for scripts and workers.

```destrier check
from redis import redis

database Cache on redis("redis://localhost:6379") {
    channel News: String
}

for item in News.listen() {
    print("news: {item}")
}
```

A **handler** is a function annotated `@Name.on(Channel)`: the program subscribes when it starts, and runs the handler for each message, in an [atomic block](../tutorial.md#atomic-blocks) like a request handler, alongside everything else. It suits a server that passes messages on to its websockets:

```destrier check
from server import Server
from redis import redis, RedisError

app = Server(title = "Chat")

database Cache on redis("redis://localhost:6379") {
    channel Said: String
}

@Cache.on(Said)
fun said(text: String) {
    app.publish("room", text)
}

@app.post("/say")
fun say(text: String) -> String ! RedisError {
    Said.publish(text)!
    "sent"
}

app.serve(port = 8000)!
```

A handler takes the message and may fail: its failure, or a panic, is printed on standard error and the next message is handled. A message that is not of the channel's type (published by another program) is reported the same way; in a `listen()` loop it is a panic. A channel declared with parameters can be published to and listened to (`Room(5).listen()`), but takes no handler.

## In atomic blocks and server handlers

Every request handler of a server runs as an [atomic block](../tutorial.md#atomic-blocks), and Redis keys take part in it like database writes:

- **Writes are held** while the block runs and sent together, in one Redis transaction (`MULTI`/`EXEC`), when it succeeds. A block that fails or panics sends nothing.
- **Reads are watched**: when another client changed a key the block read before its writes were sent, the block runs again from the start, so it always acts on values that were current together. A busy key gets up to 100 tries.
- Reads do **not** see the block's own held writes: in a block, `push` then `size` gives the size from before the push.
- What `pop` and `add` give inside a block comes from Redis as it was: `add` gives the count read plus the step (the count is not watched, so two requests adding at once both count, and may both get the same number back); `pop` gives the first item, which is removed when the block commits.

Redis cannot hold its writes until a database commits, so they are sent first. A database transaction that then conflicts cannot run the block again without counting twice: that is a panic, which names it.

Outside an atomic block, every command runs at once.

## Stores kept in Redis

`store Name: T on redis(url)` is a [store](stores.md) whose values live in Redis, under keys `Name:key`, shared by every process using that server. Its functions are the same, `get`, `put`, `change` and `forget`, and so is the way they take part in atomic blocks; a store's functions cannot fail, so a Redis failure is a panic (a 500 answer in a request handler). Redis decides which keys it drops when its memory is full (its `maxmemory-policy`), so a store kept there has no `limit`; give its keys an expiry instead.

```destrier check
from server import Server
from redis import redis
from system import environment
from time import Duration

app = Server(title = "Counter")

store Visits: Int on redis(environment("REDIS_URL") ?? "redis://localhost:6379")

fun bump(count: Int?) -> Int {
    (count ?? 0) + 1
}

@app.post("/pages/{page}/visit")
fun visit(page: String) -> Int {
    Visits.change(page, bump, expires = Duration.of_days(30))
}

app.serve(port = 8000)!
```

Outside an atomic block, `change` watches the key, and tries again when another client wrote it first.

## Other commands

The block's `run(words)` sends any command at once (even inside an atomic block) and gives its `Reply`: `kind` is `"nothing"`, `"text"`, `"number"`, `"list"` or `"error"`, with `text`, `number` or `items`.

```destrier check
from redis import redis, RedisError

database Cache on redis("redis://localhost:6379") {
    counter Hits
}

fun memory() -> String ! RedisError {
    reply = Cache.run(["INFO", "memory"])!
    reply.text
}
```

## Effects

Each declared key (a whole family for keys with parameters) is a target of its own, `redis Inbox` in `dst graph` (see [effects](../language/effects.md)): reads of a key may run together, and a write waits for the reads and writes of that key written before it. A block's `run` is a target of its own, `redis Cache`.

## Redis Cluster

A Redis Cluster splits its keys between its nodes. Give `redis(url)` the URL of any node: when a node answers that a key is kept elsewhere, the command goes there, and the program remembers which node keeps that part of the keys, so later commands go straight to it. A node's URL is the one given with its host and port changed, so a password and options apply to every node.

- An [atomic block](#in-atomic-blocks-and-server-handlers) sends its writes in one transaction per node. Writes on keys of different nodes are each made together on their node, but not all at once: give keys that must change together a shared `{tag}` in their names (`Cart("\{5}")` and `Seen("\{5}")` are kept by one node, as Redis hashes only the text between braces).
- `run(words)` sends a command without a key (`INFO`, `FLUSHDB`) to the node of the URL given.
- [Tables on Redis](#tables-on-redis) use commands over many keys at once, so they need a single Redis server, not a cluster.

## Connections

Each process keeps up to 16 idle connections per URL and opens more when it needs them. A connection that breaks is closed, and the command fails with a `RedisError`; the next command opens a new one. A listener or handler whose connection breaks connects again, once a second, and prints why on standard error until it is back.
