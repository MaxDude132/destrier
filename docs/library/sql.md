# SQL databases

`from sql import sqlite, postgres, mysql, mariadb, connect, SqlError, Translated`

A program declares each database it uses: where it lives and its schema. Every table becomes a class of rows with functions to find, add, change and delete them, and the database runs raw SQL that the compiler reads. SQLite, Postgres, MySQL and MariaDB are all built into `dst`: a program needs no database library or client installed to run.

```destrier
from sql import sqlite, SqlError

database Shop on sqlite(":memory:") {
    table User {
        name: String
        email: String unique
        age: Int
        active: Bool = true
    }
    table Order {
        user: User on delete cascade
        total: Float
    }
}

fun run() -> Unit ! SqlError {
    ana = User.create("Ana", "ana@example.com", 31)!
    User.create("Ben", "ben@example.com", 17, active = false)!
    Order.create(ana.id, 12.5)!
    Order.create(ana.id, 40.0)!
    for user in User.filter(User.age >= 18).order_by(User.name).all()! {
        print("{user.name} is {user.age}")
    }
    big = Order.filter(Order.total > 20.0 && Order.user.name == "Ana").count()!
    print("{big} big order")
}

run()!
```

```text output
Ana is 31
1 big order
```

## Declaring a database

```text
database Name on location {
    languages ["en", "fr"]
    table Name { fields }
    table Other
    view name { "SELECT ..." }
    trigger name before|after insert|update|delete on Table { "SQL; SQL" }
}
```

**Tables.** Each table is a class named like the table, usable anywhere in the program (and importable from other files, like any class). Its fields are its columns:

| Field type | SQLite column | Postgres column | MySQL and MariaDB column |
| --- | --- | --- | --- |
| `Int` | `INTEGER` | `BIGINT` | `BIGINT` |
| `Float` | `REAL` | `DOUBLE PRECISION` | `DOUBLE` |
| `String` | `TEXT` | `TEXT` | `TEXT`; `VARCHAR(255)` when unique (alone or with others) |
| `Bool` | `INTEGER` (0 or 1) | `BOOLEAN` | `BOOLEAN` |
| `Date` (from `time`) | `TEXT`: `2026-12-14` | `DATE` | `DATE` |
| `Instant` (from `time`) | `TEXT`: UTC `2026-12-14 09:30:00.250000` | `TIMESTAMPTZ` | `DATETIME(6)`, in UTC |
| `Uuid` (from [`uuid`](hashes-and-ids.md#uuids)) | `TEXT`: lowercase `0192f1c4-7e3a-7b1e-9c4d-5a6b7c8d9e0f` | `UUID` | `CHAR(36)`, lowercase |
| `Decimal(p)`, `p` digits after the point (from [`decimal`](text-lists-numbers.md#decimal)) | `DECIMAL(18, p)`, a number | `NUMERIC(18, p)` | `DECIMAL(18, p)` |
| `Vector(n)`, `n` numbers (see [Vector columns](#vector-columns)) | `TEXT`: `[0.1,0.2,0.3]` | `vector(n)`, from pgvector | `VECTOR(n)`: MySQL 9 or newer, MariaDB 11.7 or newer |
| `Translated<T>`, `T` one of the above but a `Uuid`, a `Vector` or an enum | rows of the table's translation table, one per language (see [Translated columns](#translated-columns)) | the same | the same |
| an enum of the program (not generic) | `TEXT`: the variant's name, or the JSON object of a variant with fields (as [`to_json`](json.md) writes it) | `TEXT`, the same | `TEXT` (`VARCHAR(255)` when unique), the same |
| `T?` | the same, allowing `NULL` | the same, allowing `NULL` | the same, allowing `NULL` |

- Every table has an `id: Int` key, added for you and given by the database when a row is created.
- `unique` after a field's type makes the column unique.
- `(index)` after it keeps an index on the column, for raw SQL; the queries the compiler reads get their [indexes](#indexes) without it.
- A `Decimal` column holds at most 15 digits, which every database keeps exactly. Writing a value with more digits after the point than the column has is a `SqlError`: say how to round it with `.round(2)`. `sum`, and `+`, `-` and `*` by an `Int` in `update`, stay exact; `average` gives a `Float`.
- A default value (`active: Bool = true`) becomes the column's SQL default when it is a literal, and makes the argument optional in `create`.
- In SQL, a table's name is its class name in snake case (`OrderItem` is `order_item`), and a column's name is its field's name. Generated SQL always quotes names, so `user` and `order` are fine as table names.
- An enum column compares and updates by value: `Task.filter(Task.status == Status.Done)`, `.update(status = Status.Open)`. Its default (`status: Status = Status.Open`) is given by `create`, not by SQL. Changing a `String` column to an enum is a change of type for `dst migrations make`.
- A `Date` or `Instant` column compares, orders and updates as dates and instants do: `Post.filter(Post.published >= start).order_by(Post.edited.descending())`, `.update(archived = today)`. An instant is kept to the microsecond (Postgres's precision; the nanoseconds below are dropped), on both databases. SQLite holds both as fixed-width text, so they sort right for years 1 to 9999; its own `CURRENT_DATE` and `CURRENT_TIMESTAMP` write the same forms. A default that is not a literal (`created: Instant = now()`) is given by `create`, like any other. In JSON, a row's dates are written as text (`"2026-12-14"`, `"2026-12-14T09:30:00.25Z"`), see [json](json.md).
- A column may not be named like a table function (`filter`, `get`, `create`, `save`, `delete`...), nor, in a table with translated columns, `language` or `translate`.

**References.** A field whose type is another table of the same database refers to one of its rows: `user: User` makes the column `user_id`, and the row's field `user_id: Int`. What happens to the referring rows when the row referred to is deleted is written after the type:

| | When the user is deleted |
| --- | --- |
| `on delete cascade` | its orders are deleted too |
| `on delete clear` | their `user_id` becomes `none` (the field must be optional: `user: User?`) |
| `on delete restrict` (the default) | the delete fails while orders refer to it |

**Many-to-many relations.** A field whose type is a `List` of another table's rows links each row to any number of those, and each of those to any number of rows: `technologies: List<Technology>` in table `Project`. It is no column: the links are rows of a link table, made for the relation (see [Many-to-many relations](#many-to-many-relations)).

**Views and triggers** are SQL, which the compiler reads to know which tables they reach (see [Effects](#effects-run-in-order-per-table)). A view can be read in raw SQL. A trigger's body is one or more statements separated by `;`, and may use `new` and `old`:

```destrier check
from sql import sqlite, SqlError

database Shop on sqlite("shop.db") {
    table Order {
        total: Float
    }
    table Audit {
        note: String
    }
    view BigOrder {
        "SELECT id, total FROM \"order\" WHERE total > 100"
    }
    trigger audit after insert on Order {
        "INSERT INTO audit (note) VALUES ('order ' || new.id)"
    }
}
```

### Tables in files of their own

A big project need not keep every table in one block. A table can be declared at the top level of any file, as `table Name { fields }`, and its database lists it on a line of its own as `table Name`, with no body. The database's file imports it like any other name. Listed tables and tables written in the block mix freely:

```text
// shop/users.dst
enum Role { Customer, Staff }

table User {
    name: String
    role: Role = Role.Customer
}

// shop/orders.dst
from .users import User

table Order {
    user: User on delete cascade
    total: Float
}

// shop/database.dst
from sql import sqlite
from .users import User
from .orders import Order

database Shop on sqlite("shop.db") {
    table User
    table Order
    table Note {
        order: Order on delete cascade
        text: String
    }
}
```

- A table declared outside a database is the same table as one written inside it: a class of rows named like it, the same columns, references, many-to-many relations (`through` names a table imported like any other), triggers and views, and the same SQL name.
- References between tables in different files import the other table (`from .users import User`). Files may import each other in a cycle (`User` with a `teams: List<Team> back users` and `Team` referring back to `User`).
- Each table declared outside a database is listed by exactly one database. A table no database lists, a table listed twice, and a listed name that is no such table (not declared or imported, or a class) are errors. A database lists a table under its own name: importing it with `as` and listing the new name is an error.
- A program that imports a table but not its database (a script using `from shop.users import User` only) still gets the database: the loader finds the file of the project that lists the table and loads it too, as if imported. The language server checks a table's file the same way.
- Migrations stay beside the file that declares the database (`shop/migrations/Shop/` above). `dst migrations make` reads the listed tables from their own files, and writes them in the migration as it would any table. A migration's `data` block sees the tables as they were, and the names their columns use (an enum declared beside a table) from the tables' files.

## Where it lives

The expression after `on` gives the database's place. It is read when the database is first used, so it can come from the environment:

```destrier check
from sql import postgres, SqlError
from system import environment

database Shop on postgres(environment("SHOP_DATABASE") ?? "postgres://shop@localhost/shop") {
    table User {
        name: String
    }
}
```

- `connect(url)`: any kind, chosen by the URL, so that one program can use SQLite in one place and Postgres or MySQL in another with no change to its code: `sqlite:path` (also `sqlite:///absolute/path`, and `sqlite::memory:`), `postgres://...` (also `postgresql://...`), `mysql://...`, `mariadb://...`, `mongodb://...` or `redis://...` (also `rediss://...`), read as below. Any other URL fails every statement with a `SqlError`. The compiler writes every statement for each kind of database; raw SQL that only some of them understand fails on the others when it runs. A database that runs raw SQL, or has views or triggers, cannot be on MongoDB or Redis: such a URL then fails when the database is first used, naming why.

```destrier check
from sql import connect, SqlError
from system import environment

database Shop on connect(environment("SHOP_DATABASE") ?? "sqlite:shop.db") {
    table User {
        name: String
    }
}
```

- `sqlite(path)`: a SQLite database in a file, created if missing; `":memory:"` for one that lives only while the program runs (one database for the whole program, which every connection of the pool opens). Files use write-ahead logging, so readers and a writer can work at once; in memory, reads run at once with each other, and a write waits for the reads running to end (new reads wait for it).
- `postgres(url)`: `postgres://user:password@host:port/name?sslmode=...`. Every part may be left out, as with libpq: the user defaults to `PGUSER` or `USER`, the password to `PGPASSWORD`, the host to `localhost`, the port to 5432 and the database to the user's name. A host starting with `/` is the folder of the server's Unix socket. Signing in works with `scram-sha-256`, `md5` and `password`.
- `mysql(url)` (MySQL 8.0 or later) and `mariadb(url)` (MariaDB 10.6 or later): `mysql://user:password@host:port/name?ssl-mode=...` (`mariadb://` the same). The user defaults to `USER`, the password to `MYSQL_PWD` (else none), the host to `localhost` and the port to 3306; a host starting with `/`, or `?socket=/path`, is the server's Unix socket. Signing in works with `caching_sha2_password` (MySQL's default: over TLS or a socket, or else with the server's RSA key) and `mysql_native_password`. The two are separate kinds, as their SQL differs: a `mysql` URL on a MariaDB server (or the other way round) fails with a `SqlError` saying which it is. See [MySQL and MariaDB](#mysql-and-mariadb) for what differs.
- `mongo(url)` (MongoDB 6.0 or later, run as a replica set): `mongodb://user:password@host:port/name?tls=true&authSource=admin`. A user signs in with `SCRAM-SHA-256`, against `authSource` (`admin` when not given); the host defaults to `localhost` and the port to 27017. `mongodb+srv://user:password@cluster0.example.com/name` (as Atlas gives) names the replica set by a DNS name: its SRV records give the members, its TXT record may add `authSource`, TLS is on unless the URL says `tls=false`, and the answer is kept a minute (not on Android, nor in pages). `readPreference=secondary` sends atomic blocks that only read to a secondary (see [MongoDB](#mongodb)). See [MongoDB](#mongodb) for what differs.
- `redis(url)`, from the [`redis`](redis.md) module: tables kept in Redis, with the URLs of that module. See [Redis](#redis) for what differs.
- `ssl-mode` is read as MySQL's client reads it: `DISABLED`, `PREFERRED` (the default), `REQUIRED`, `VERIFY_CA` and `VERIFY_IDENTITY`, with the trusted authorities in `ssl-ca=path` (libpq's words, `sslmode=require` and so on, work too).
- `sslmode` is read as libpq reads it: `disable`, `prefer` (the default: TLS when the server offers it, with no certificate check), `require` (TLS, no certificate check unless `sslrootcert` is given), `verify-ca` (the certificate must be signed by a trusted authority) and `verify-full` (and must name the host). Trusted authorities are the system's, or those in the file `sslrootcert=path`. TLS is Mbed TLS, compiled into `dst`.

Each database keeps a pool of connections, shared by the statements that run at the same time. Each connection keeps the statements it has prepared (up to 64; 256 on MySQL and MariaDB), so a statement that runs again is not parsed again.

### The schema is checked

The declaration is the database's schema: the compiler knows every table, reference, view and trigger, and so every table a statement can reach. When a program first uses a database:

- if it holds none of the declared tables, they are all created (with their views and triggers), all or nothing;
- otherwise it must match the declaration exactly: the same tables, columns, types, keys, unique columns, references and triggers, and no other trigger (or rule) on those tables but the runtime's own (`dst_vector_...`, which record a [vector index](#vector-columns)'s changes on SQLite). If not, the first statement fails with a `SqlError` naming the difference. Other tables may be there, and other indexes.

Then the [indexes](#indexes) the program's queries need are made, those the database does not have yet.

To change a schema that a database already has, write [migrations](#migrations). Once a database has migrations, a program also checks that the database has had exactly its migrations.

### MySQL and MariaDB

Every connection is set up so that the compiler's SQL means the same as on the other databases: ANSI mode (`"name"` is a name, `||` joins text), standard string literals (a `\` is a backslash), strict, in UTC, and comparing text exactly (`utf8mb4_bin`): `==` and unique columns care about case and accents, as on SQLite and Postgres, and `icontains` is the way to ignore case. What still differs:

- A unique `String` column is `VARCHAR(255)`, because neither server can key a `TEXT` column: writing a longer value there fails with a `SqlError`. Other `String` columns are `TEXT`, of any length.
- `create` and `save` read the row back: MariaDB with `INSERT ... RETURNING`, MySQL (which has no `RETURNING`) with the row of `LAST_INSERT_ID()`; `save` reads the row again after the `UPDATE` on both. Raw SQL is run as written: `RETURNING` (on MySQL, and in an `UPDATE` on MariaDB) and `ON CONFLICT` are not theirs (`ON DUPLICATE KEY UPDATE` is).
- A change of the schema cannot be rolled back: the tables of a new database are created one after the other, and a migration applies its statements one by one. When one fails, `dst migrate` stops and lists those of the migration that were applied; the migration is not recorded, so undo them (or take them out of the migration) and run it again. One program applies migrations at a time (a named lock).
- `atomic` blocks run `SERIALIZABLE`, as on Postgres; two transactions waiting for each other (a deadlock) or a lock waited for too long make one of them run again, as a conflict does.

### MongoDB

Tables are collections, with the same functions as on the other databases: the compiler writes each statement once, and the runtime turns it into MongoDB's commands the first time it runs: a `find` for a query of one table whose condition is only `==` and lists (`ids.contains(User.id)`) on its own columns, joined with `&&`, ordered by its own columns (a `get` by id, a filter on a column, a page of a table), else an aggregation, with `$lookup` for references and subqueries. What differs:

- Rows are documents whose `_id` is the row's `id`, an `Int` counted per collection (in `destrier_counters`), as SQL databases count theirs.
- The schema is enforced: each collection has a `$jsonSchema` validator (the column types, which columns may be `none`), and unique indexes for unique columns. Defaults, and what deleting a referenced row does, are kept by the runtime, which also checks that references exist. A database is checked against its validators and indexes when first used, as SQL databases are against their catalog; migrations change the documents (`updateMany`) and then the validators.
- `atomic` blocks are MongoDB transactions, which need a replica set: a single server (even one alone) is started as a replica set of one (`mongod --replSet rs0`, then `rs.initiate()`). Connecting to a server that is not fails, saying so. A block whose transaction meets another's runs again, as on Postgres. An `atomic` block inside another that fails after writing undoes the whole outer block, since MongoDB cannot undo part of a transaction.
- With `readPreference=secondary` in the URL (or `secondaryPreferred`, `nearest`), an `atomic` block that the compiler finds only reads the database runs on a secondary, so that reads spread over the replica set. MongoDB runs transactions on the primary only, so such a block is no transaction: each of its reads is a snapshot read, all at the same time (the first read's), so the block still sees the database as one moment, as it would alone. A secondary can be a moment behind the primary: such a block may not yet see what another just wrote. Blocks that write, and statements outside `atomic` blocks, stay on the primary. With `secondary`, a reading block fails when no secondary answers; with the others it then runs on the primary (looking for a secondary again 30 seconds later).
- MongoDB ends a transaction that runs longer than 60 seconds (its `transactionLifetimeLimitSeconds`), and the block fails, saying so. Inside a block, inserts into a table with no unique column are sent to MongoDB together (up to 1,000 at once) rather than one by one, and ids are counted in blocks, so a block inserting 100,000 rows takes seconds; ids unused at the end are given back, so they are the same as one at a time would give unless another program inserted meanwhile.
- The derived [indexes](#indexes) are MongoDB indexes (`createIndexes`), named as on the other databases, each ending with `_id` so that rows come in order with no sort. Rows that tie in an `order_by` come in the order they were made, or newest first when its first column goes down (`order_by(score.descending())`), so that the index read backwards serves it, as on SQL databases.
- A change of the schema (a migration's) commits what came before it, as on MySQL: when a migration fails after one, `dst migrate` lists what was applied.
- There is no raw SQL, no views and no triggers: a database fixed to `mongo(...)` that has them does not compile. Instead, `Shop.command(json)` sends a MongoDB command written as JSON (`"\{\"count\": \"user\"}"`) and gives the reply as JSON; it exists only on a database fixed to `mongo(...)`. In a migration's `data` block, the SQL that `dst migrations make` writes runs on MongoDB too.
- Text compares exactly, as on the other databases; `contains`, `starts_with` and `icontains` are regular expressions.

### Redis

A database fixed to `redis(url)` (from the [`redis`](redis.md) module) keeps its tables in Redis, with the same functions as on the other databases, and may also declare Redis's own keys and channels (see [Redis](redis.md)). Redis runs no queries: the runtime runs each statement itself, reading only what Redis's own structures point it to. What differs:

- A row is a hash, `t:<table>:<id>`; its `id` is an `Int` counted per table. Every column but vectors is indexed: a set of the ids of the rows holding each value, and for `Int` and `Float` columns a sorted set by value. A condition `==`, `in`, `== none`, or a range on a number or on `id` reads only those sets; the rows found are then checked against the whole condition, and what the sets cannot answer (`contains`, a computed value) is worked out on those rows. A filter with no such part reads every row of the table, so filter on columns where you can.
- Defaults, columns that may not be `none`, references (and what deleting a referenced row does) and unique columns are enforced by the runtime. The schema is kept in Redis (`destrier:schema:<database>`) and checked when the database is first used; migrations change the rows, and make a reshaped table's indexes again.
- `atomic` blocks read with `WATCH` and write in one `MULTI`/`EXEC` when they end: when another client changed what a block read, it runs again, as on Postgres. Each statement outside a block does the same on its own.
- There is no raw SQL, no views and no triggers, as on MongoDB; `run([...])` sends any Redis command instead. In a migration's `data` block, the SQL that `dst migrations make` writes runs on Redis too.
- Text compares exactly; `lower` (and so `icontains`) knows the letters of ASCII and Latin-1.
- `DESTRIER_REDIS_LOG=1` prints each statement the runtime runs.

## Rows: the table functions

A table's class has these functions. Those that run a statement give `... ! SqlError`.

| Function | Gives | Notes |
| --- | --- | --- |
| `User.create(name, email, age)` | `User ! SqlError` | Adds a row; arguments in field order, defaulted and optional ones may be left out or named; a reference takes the id (`Order.create(user_id, total)`) |
| `User.create_or_update(name, email, age)` | `User ! SqlError` | Like `create`, but the row with the same unique value gets these values instead, all of them, when there is one; for a table with one `unique` column |
| `User.get(condition)` | `User ! SqlError` | The one row that matches; fails when none or several do |
| `User.filter(condition)` | a query | The rows that match |
| `User.exclude(condition)` | a query | The rows that do not |
| `User.order_by(User.name, User.age.descending())` | a query | Sorted by these columns, also through references (`Order.user.name`); `none` sorts first |
| `User.limit(count)`, `User.skip(count)` | a query | At most `count` rows; leave the first `count` out |
| `User.all()`, `.first()`, `.count()`, `.exists()` | as below | On the whole table |
| `row.save()` | `User ! SqlError` | Writes every field of `row` (a copy made with `with`) to its row, found by id |
| `row.delete()` | `Int ! SqlError` | Deletes its row; gives the number deleted |
| `order.user` | `User ! SqlError` | The row a reference refers to, fetched (see below) |
| `Post.language(code)` | a query | Reads translated columns in that language only (see [Translated columns](#translated-columns)) |
| `post.translate(code, title = ...)` | `Post ! SqlError` | Writes one language of the row's translated columns |

A query (`User.filter(...)`) can be narrowed further with the same `filter`, `exclude`, `order_by`, `limit` and `skip`, and is run by one of:

| Method | Gives |
| --- | --- |
| `all()` | `List<User> ! SqlError` |
| `first()` | `User? ! SqlError` |
| `get()` | `User ! SqlError`, the only row |
| `count()` | `Int ! SqlError` |
| `exists()` | `Bool ! SqlError` |
| `sum(User.age)` | `Int ! SqlError` or `Float ! SqlError`, as the column: 0 without rows. Computed too: `sum(Item.price * Item.stock)` |
| `average(User.age)` | `Float? ! SqlError`: `none` without rows |
| `minimum(User.age)`, `maximum(User.age)` | the column's type `? ! SqlError`: `none` without rows |
| `values(User.city)` | `List<String> ! SqlError`: the column's different values, sorted, without `none` |
| `update(name = "x", age = 3)` | `Int ! SqlError`: sets these columns of every matching row; gives how many changed. A value may use the row's own columns: `update(stock = Item.stock - 1)` |
| `delete()` | `Int ! SqlError`: deletes every matching row; gives how many |

An `update` value that uses the row's columns is computed by the database, row by row, in the same statement: `Item.filter(Item.id == id).update(stock = Item.stock - count)` takes stock without reading it first, so two programs doing it at once cannot lose a change. It may use the table's own required columns, values of the program, `+`, `-` and `*` on numbers, `/` on `Float`s and `+` on `String`s.

A query's type is the table's name followed by `.Query`, so a function can give one for its callers to narrow and run:

```destrier check
from sql import sqlite, SqlError

database Shop on sqlite(":memory:") {
    table Order {
        total: Float
        paid: Bool = false
    }
}

fun unpaid() -> Order.Query {
    Order.exclude(Order.paid)
}

fun settle_small(limit: Float) -> Int ! SqlError {
    unpaid().filter(Order.total < limit).update(paid = true)!
}
```

Rows are values like any other: a row read is not tied to the database, and changing one is `row.with(age = 32).save()?`.

### Conditions

A condition is a Destrier expression about the table's columns, written with the table's name: `User.age >= 18`. The compiler turns it into SQL, and every value in it into a bound parameter, so a value never becomes part of the SQL text.

- Comparisons `==`, `!=`, `<`, `<=`, `>`, `>=` between a column and a value, or two columns; `column == none` and `column != none` for optional columns.
- `&&`, `||` and `!`; a `Bool` column alone (`User.active`).
- On `String` columns: `starts_with(text)`, `ends_with(text)`, `contains(text)` (matched literally, `%` and `_` included, and the case of letters too, on SQLite as on Postgres), `istarts_with(text)`, `iends_with(text)` and `icontains(text)` (the same, ignoring the case of letters, accented ones too: `ILIKE` on Postgres, `lower(...) LIKE lower(...)` on SQLite) and `is_empty()`. The compiler writes each statement for the kind of database it runs on, every kind for `connect(URL)`, so each can be spelled the way its database does best. On SQLite the runtime makes `LIKE` case-sensitive and gives `lower`/`upper` the case mapping of `lowercase`/`uppercase`, so a program's own SQL there agrees with Postgres too (on Postgres, `lower` follows the database's locale: one made with the `C` locale changes ASCII letters only).
- Through references: `Order.user.name == "Ana"` is about the user of each order, any number of references deep; through [relations](#conditions-through-relations), about some related row.
- One of several values: `ids.contains(User.id)`, `["Ana", "Ben"].contains(User.name)`, with a list of values of the column's type (not for enum columns). An empty list matches no row.
- Values may be any expression that does not mention the table: `User.age > limit + 1`.

```destrier
from sql import sqlite, SqlError

database School on sqlite(":memory:") {
    table Student {
        name: String
        grade: Int
        nickname: String?
    }
}

fun run() -> Unit ! SqlError {
    Student.create("Alice", 90, nickname = "Al")!
    Student.create("Bob", 72)!
    Student.create("Carla", 85)!
    passing = 80
    good = Student.filter(Student.grade >= passing).exclude(Student.nickname == none).all()!
    print(good.map(name_of).join(", "))
    raised = Student.filter(Student.name.starts_with("B")).update(grade = 75)!
    print("raised {raised}")
    best = Student.order_by(Student.grade.descending()).first()!
    print(best ? best.name : "nobody")
}

fun name_of(student: Student) -> String {
    student.name
}

run()!
```

```text output
Alice
raised 1
Alice
```

### References are fetched

Reading a reference of a row fetches the row it refers to: `order.user` is a `User ! SqlError`, read from the database when the expression runs. No `get` is needed.

Reading references one row at a time never runs one query per row (N+1). The rows one query reads (`all()`, a relation's `all()`, raw SQL rows) remember that they were read together: the first time a reference is read on one of them, the rows it refers to are fetched for all of them, with one query, and the others read theirs from there. It does not matter how the row is reached: a `for` loop, a helper function called with the row, `map`, recursion, a list filtered first. A chain (`order.user!.company!`) costs one query per step, not per row:

```destrier
from sql import sqlite, SqlError

database Shop on sqlite(":memory:") {
    table User {
        name: String
    }
    table Order {
        user: User on delete cascade
        total: Float
    }
}

fun line(order: Order) -> String ! SqlError {
    "{order.total} for {order.user!.name}"
}

fun run() -> Unit ! SqlError {
    ana = User.create("Ana")!
    ben = User.create("Ben")!
    Order.create(ana.id, 12.5)!
    Order.create(ben.id, 8.0)!
    Order.create(ana.id, 40.0)!
    // Two queries in all: the orders, then their users.
    for order in Order.order_by(Order.total).all()! {
        print(line(order)!)
    }
}

run()!
```

```text output
8.0 for Ben
12.5 for Ana
40.0 for Ana
```

In a `for` loop over a list of rows, references read on the loop's row are also fetched before the loop starts, in loops nested inside too. Reading together never changes what a row sees: if the loop (or anything it calls) writes the table fetched, the rows fetched ahead are dropped and each is fetched again on its own, one query per row. Rows are fetched by groups of at most 10000 ids per query. `DESTRIER_SQL_LOG=1` prints every statement to standard error as it runs, and the `BEGIN` of each `atomic` block's transaction, to see what a program sends.

### Queries per row

A query written for each row, comparing a column with a field of the row, is read for all the rows of the row's query at once too: the compiler rewrites it into one query with `IN (...)`, made the first time, and each row takes its part:

```destrier
from sql import sqlite, SqlError

database Shop on sqlite(":memory:") {
    table User {
        name: String
    }
    table Order {
        user: User on delete cascade
        total: Float
    }
}

fun run() -> Unit ! SqlError {
    ana = User.create("Ana")!
    ben = User.create("Ben")!
    Order.create(ana.id, 12.5)!
    Order.create(ana.id, 40.0)!
    // Two queries in all: the users, then the orders of all of them.
    for user in User.all()! {
        print("{user.name}: {Order.filter(Order.user_id == user.id).count()!}")
    }
}

run()!
```

```text output
Ana: 2
Ben: 0
```

This is done for `filter` and `get` whose condition holds `Table.column == name.field` (an `Int` or `String` column, and the field of a row read by a query), joined with `&&` to anything else that does not read the row; `order_by`, `skip`, `limit` and `count` after it are applied to each row's part. Any other query that reads the row of a `for` loop over rows (`Order.total > user.cap`, a value computed from the row first, raw SQL) would run once per row: it is a compile error, with a way out in its help. Writes (`update`, `delete`, `execute`) per row are allowed.

### Totals per group

There is no "group by" to write. Ask for the total of each group where you need it, and the compiler has the database group the rows, with one statement for the whole loop:

```destrier
from sql import sqlite, SqlError

database Shop on sqlite(":memory:") {
    table Sale {
        country: String
        amount: Int
    }
}

fun run() -> Unit ! SqlError {
    for amount in [5, 7, 11] {
        Sale.create("France", amount)!
    }
    Sale.create("Canada", 40)!
    for country in Sale.values(Sale.country)! {
        sold = Sale.filter(Sale.country == country)
        print("{country}: {sold.sum(Sale.amount)!} in {sold.count()!} sales")
    }
}

run()!
```

```text output
Canada: 40 in 1 sales
France: 23 in 3 sales
```

This works in a loop over rows (`Order.filter(Order.user_id == user.id).sum(Order.total)`) and in one over a list of `Int`s or `String`s. In a loop over rows, a total of the first rows of each (`limit` or `skip` before `sum`) would run once per row: it is a compile error.

### Adding many rows

A `for` loop over a list or a range whose body only adds a row sends the rows together, up to 1000 per statement, without anything to write:

```destrier check
from sql import sqlite, SqlError

database Shop on sqlite(":memory:") {
    table Tag {
        word: String unique
    }
}

fun add(words: List<String>) -> Unit ! SqlError {
    for word in words {
        Tag.create(word.trim())!
    }
    ()
}
```

The outcome is the loop's own: if a row cannot be added, the rows before it are there and the failure is that row's (inside `atomic`, none is kept). The body may first work out values; if it prints, reads or writes anything else, or uses the row created, each row is added on its own. So are rows on Redis, and rows with translated columns.

## Many-to-many relations

A relation links rows of two tables both ways: a project uses several technologies, and a technology is used by several projects.

```text
name: List<Table> [through LinkTable] [back other_name]
```

```destrier
from sql import sqlite, SqlError

database Site on sqlite(":memory:") {
    table Technology {
        name: String unique
    }
    table Project {
        title: String
        technologies: List<Technology> back projects
    }
}

fun names(technologies: List<Technology>) -> String {
    technologies.map(name_of).join(", ")
}

fun name_of(technology: Technology) -> String {
    technology.name
}

fun run() -> Unit ! SqlError {
    rust = Technology.create("Rust")!
    go = Technology.create("Go")!
    site = Project.create("Site")!
    tool = Project.create("Tool")!
    site.technologies.add(rust)!
    site.technologies.add(go)!
    tool.technologies.set([rust])!
    print(names(site.technologies.all()!))
    print(rust.projects.count()!)
    // Two queries in all: the projects, then their technologies.
    for project in Project.order_by(Project.title).all()! {
        print("{project.title}: {names(project.technologies.all()!)}")
    }
    print(Project.filter(Project.technologies.name == "Go").count()!)
}

run()!
```

```text output
Rust, Go
2
Site: Rust, Go
Tool: Rust
1
```

**The link table.** Without `through`, the relation gets a table of its own, which the program never names: `project_technologies` (the table's SQL name, `_`, the relation's name), with an `id`, `project_id` and `technology_id`, both `on delete cascade`, and the pair unique. Deleting a project or a technology deletes its links. For a relation of a table with itself (`friends: List<Person>`), the columns are `from_person_id` and `to_person_id`. Raw SQL reads it by that name.

**`through`** names a table of the database to hold the links instead, for links with data of their own. It must refer once to each of the two tables (for a table with itself, twice: first to the row the relation starts from), and its other columns are given to `add`:

```destrier check
from sql import sqlite, SqlError

database Studio on sqlite(":memory:") {
    table Person {
        name: String
    }
    table Project {
        title: String
        people: List<Person> through Role
    }
    table Role {
        project: Project on delete cascade
        person: Person on delete cascade
        title: String
        hours: Int = 0
    }
}

fun staff(project: Project, ana: Person) -> Unit ! SqlError {
    project.people.add(ana, "lead", hours = 12)!
}
```

The link table is an ordinary table too: `Role.filter(Role.hours > 10)`.

**`back`** names the relation on the other table's rows: with `back projects`, `technology.projects` reads it from a technology, with everything below. Without `back`, only the declaring table reads it.

### Reading and changing links

`project.technologies` is a query of the related rows, in the order they were linked: it is narrowed and run like any query (`filter`, `exclude`, `order_by`, `limit`, `skip`, then `all`, `first`, `get`, `count`, `exists`), and it changes the links:

| Method | Gives | Does |
| --- | --- | --- |
| `add(row)` | `Unit ! SqlError` | Links `row`; a link already there is left as it is. With `through`, the link table's other columns follow, by position or name |
| `remove(row)` | `Unit ! SqlError` | Removes the link to `row` |
| `set(rows)` | `Unit ! SqlError` | Leaves exactly these links: removes the others, adds those missing, keeps those there (and their `through` columns). Not given when a `through` table has required columns |
| `clear()` | `Unit ! SqlError` | Removes every link of the row |

The rows themselves are never deleted by these: `technology.delete()` deletes a technology (and its links).

`project.technologies.all()` (or `first`, `count`, `exists`) on a row read by a query is read from one query for every row of that query, as [references](#references-are-fetched) are, whether in a `for` loop, a helper or `map`; if a loop writes either table, each is read again on its own.

### Conditions through relations

A condition follows a relation like a reference: `Project.filter(Project.technologies.name == "Rust")` gives the projects with at least one technology named Rust, each once.

- Within one condition, everything said through a relation is about the same related row: `filter(Project.technologies.name == "Rust" && Project.technologies.stable)` needs one technology that is both. Said in two `filter` calls, each may be about a different one.
- `Project.technologies == rust` and `!=` compare the related row; `Project.technologies == none` gives the rows with no link at all.
- `exclude(...)` gives the rows for which no related row matches: `Project.exclude(Project.technologies.name == "Rust")` is every project without Rust, including those with no technology.
- Back names work the same way: `Technology.filter(Technology.projects.title == "Site")`.

### Migrations

`dst migrations make` writes a relation as a step like a column's, `add Project.technologies: List<Technology> back projects`, and the made link table is created, renamed and dropped with it: renaming the table that declares it, or the relation, keeps the links. Dropping it (`destructive drop Project.technologies`) drops them. Changing what a relation links (its table, or its `through`) is a drop and an add.

## Translated columns

A column whose type is `Translated<T>` holds one value per language, like Django's modeltranslation. The database lists its languages, the default first, and a row reads its value in any of them with `in`, which falls back to the default language when the row has none in that one:

```destrier
from sql import sqlite, SqlError, Translated

database Site on sqlite(":memory:") {
    languages ["en", "fr"]
    table Post {
        slug: String unique
        title: Translated<String>
        summary: Translated<String?>
    }
}

fun run() -> Unit ! SqlError {
    // A plain value is the default language's.
    hello = Post.create("hello", "Hello")!
    print(hello.title.in("fr"))
    hello.translate("fr", title = "Bonjour")!
    Post.create("news", Translated(Map("en" -> "News", "fr" -> "Nouvelles")))!
    for post in Post.order_by(Post.title.in("fr")).all()! {
        print("{post.slug}: {post.title.in("fr")} / {post.title.in("en")}")
    }
    found = Post.filter(Post.title.in("fr").starts_with("Bon")).language("fr").all()!
    print(found.length())
}

run()!
```

```text output
Hello
hello: Bonjour / Hello
news: Nouvelles / News
1
```

**Storage.** A table with translated columns gets a translation table, its name followed by `_translation` (`post_translation`): `id`, `row_id` (the row, deleted with it), `language`, then one column per translated column, which may be `NULL`. `row_id` and `language` are unique together. Raw SQL can read it like any table. A row's translations need a value in the default language for each translated column whose `T` is not optional: `create` and `save` fail without it, and reading a row that has none fails with a `SqlError`.

**Reading.**

- A row holds every language: `post.title` is a `Translated<String>`, read in one more query for all the rows a query gives, never one per row. `in(language)` gives a `T`, falling back to the default language; `exactly(language)` gives a `T?` with no fallback; `languages()` lists those it has.
- `.language(lang)` on a table or a query (`Post.language(lang).filter(...)`) reads only that language and the default one. Its rows' translated values are written by `to_json` as the language's value alone, `"title": "Bonjour"`; a row read with every language writes them all, `"title": {"en": "Hello", "fr": "Bonjour"}`. `parse` reads both shapes (a single value is the default language's).
- A server handler takes the language with `lang: Language` from the [`languages()` middleware](server.md) and passes it on: `post.title.in(lang)`.

**Conditions and order** name the language, with the same fallback, computed by the database: `Post.filter(Post.title.in(lang) == "Bonjour")`, `Post.title.in(lang).contains(text)`, `order_by(Post.title.in(lang).descending())`, and through references, `Post.category.name.in(lang)`. A translated column without `in` is an error there.

**Writing.**

| | |
| --- | --- |
| `Post.create("hello", "Hello")` | A plain value is the default language's value (anywhere a `Translated<T>` is expected) |
| `Post.create("hello", Translated(Map("en" -> "Hello", "fr" -> "Bonjour")))` | Several languages at once |
| `post.translate("fr", title = "Bonjour")` | Writes one language of the row, leaving its other columns and languages as they are; gives the row read again |
| `post.with(title = post.title.with_language("fr", "Salut")).save()` | Writes the row and every language its values hold; languages it does not hold are kept |

A language the database does not list fails with a `SqlError`. `update` on a query cannot set a translated column. In `create`, translated columns come after the others, required ones before those with defaults; naming them is clearest.

**Migrations.** `dst migrations make` writes translated columns like any other (`add Post.summary: Translated<String?>`), and the translation table follows its table through renames and drops. A column that becomes translated keeps its values as the default language's: a new `title_new: Translated<String>`, a `data` step copying each row's text into the translation table in SQL, then the old column dropped and the new one renamed. The way back (no longer translated) copies the default language's values the same way. A new required translated column on a table that has rows gets a `TODO_` value for them in the `data` step. The list of languages is not part of the migrations: adding one needs none.

## Vector columns

A `Vector(n)` column holds `n` numbers, such as an embedding of a text, and a query finds the rows whose vector is nearest to another: similarity search. A row's field is a `List<Float>`.

```destrier
from sql import sqlite, SqlError

database Library on sqlite(":memory:") {
    table Doc {
        title: String
        embedding: Vector(3) (index)
    }
}

fun title_of(doc: Doc) -> String {
    doc.title
}

fun run() -> Unit ! SqlError {
    Doc.create("cats", [1.0, 0.0, 0.0])!
    Doc.create("dogs", [0.9, 0.1, 0.0])!
    Doc.create("cars", [0.0, 0.0, 1.0])!
    query = [1.0, 0.0, 0.1]
    nearest = Doc.order_by(Doc.embedding.distance(query)).limit(2).all()!
    print(nearest.map(title_of))
    close = Doc.filter(Doc.embedding.distance(query) < 0.1 && Doc.title != "cats").count()!
    print(close)
}

run()!
```

```text output
["cats", "dogs"]
1
```

**Distances.** A vector column has three, each a number that is smaller for nearer vectors, used in `order_by` (nearest first; `.descending()` for farthest) and compared with a number in `filter`, `exclude` and the rest of a condition:

| | |
| --- | --- |
| `Doc.embedding.distance(v)` | cosine distance: one minus the cosine of the angle between them, from 0 (same direction) to 2 |
| `Doc.embedding.l2_distance(v)` | straight-line (Euclidean) distance |
| `Doc.embedding.inner_product(v)` | the inner product, negated (as pgvector gives it), so that a larger product sorts first |

**Sizes.** Every vector written to the column or searched with has its `n` numbers: another size fails with a `SqlError` (`a vector of size 2 where one of size 3 goes`) before the database is asked. `n` is 1 to 16000.

**Each database's own vectors.** Postgres uses pgvector (`vector(n)` and its operators `<=>`, `<->`, `<#>`): its extension must be installed on the server, and the schema creates it (`CREATE EXTENSION IF NOT EXISTS vector`, which needs a superuser where the extension is not trusted: a superuser can create it once beforehand). MariaDB uses its `VECTOR(n)` with `VEC_DISTANCE_COSINE` and `VEC_DISTANCE_EUCLIDEAN`; MySQL its `VECTOR(n)`, with the distances written as plain SQL over the numbers, since its own distance function comes only with HeatWave; SQLite keeps the text `[0.1,0.2,0.3]` and measures with a function of the runtime. All give the same rows. Only a schema with a vector column needs MySQL 9 or MariaDB 11.7; older servers serve the others.

**Indexes.** Without an index a search measures every row: exact, and fine for thousands of rows. `(index)` after the type (cosine) or `(index = l2)`, `(index = inner_product)` asks for an approximate index where the database has one, which is much faster on large tables but may miss a few of the nearest rows:

- Postgres: an HNSW index for that distance (`doc_embedding_cosine`), at most 2000 numbers;
- MariaDB: its `VECTOR INDEX`, for cosine or `l2`, one a table (the first column asking for one), on a column that is not optional;
- SQLite, MongoDB and Redis: the running program keeps the index itself (below);
- MySQL has none: the search stays exact.

A search uses the index when it orders by the distance the index is for and has a `limit`. An indexed column cannot be optional.

**The index the program keeps (SQLite, MongoDB, Redis).** These databases have no vector index that every server offers, so the program keeps one in memory: an HNSW graph of the column (16 links a node, built with a search width of 64), built when the program starts (in the background) and kept up to date from the changes the database records, the program's own and those of other programs:

- SQLite: triggers on the table add each changed row's id to a table `dst_vector_changes` (made at start-up like derived indexes, the last 100,000 changes kept);
- Redis: every transaction writing the table adds its rows' ids to the stream `t:<table>:vchanges` (about the last 100,000 kept);
- MongoDB: the collection's change stream (a replica set is already required), read on a connection of the index's own.

Each search first takes in the changes made since the last one (one cheap read when there are none), then asks the graph for the 40 nearest rows (twice the `limit` plus the rows skipped when that is more; `DESTRIER_VECTOR_EF` changes the 40), and the database runs the query on those rows only, measuring each one exactly: a row changed or deleted since is never given with an old distance (on MongoDB, when the query's conditions are equalities on columns, those documents are read with `find` and measured by the program, as SQLite and Redis rows are: faster than an aggregation measuring them). When the query's conditions leave fewer rows than its `limit`, the graph is asked for 8 then 64 times more, and past that every row is measured: a filtered search never gives fewer rows than an exact one would (Postgres's HNSW may). Inside an atomic block, its own rows are added to those the graph proposes on SQLite and Redis; on MongoDB, a block that wrote measures every document (its writes are not in the change stream until it commits). Searches made while the graph is built measure every row, and so do those made while it takes in more than 1,000 changes at once (rows loaded in bulk), which it does in the background too. A program that missed more changes than are kept builds its graph again; one whose graph holds many deleted rows builds a new one while the old one keeps serving (on MongoDB, searches measure every row meanwhile).

What it costs: the program holds every indexed vector (4 bytes a number, plus about 200 bytes of links a row), each program running against the database its own copy, and a thread building the graph when the program starts (about 0.8 s of one core for 10,000 vectors of 64 numbers): a program whose database has an indexed vector column opens it when it starts, after its migrations, without waiting for it. As with pgvector, a row whose distance is `none` (no vector, or zeros for cosine) is not in the index, so an indexed search does not give it. Measured with `benchmarks/database/vectors.dst` (10,000 vectors of 64 numbers, one thread): see `benchmarks/README.md`. `dst migrations make` writes `Vector(n)` and `(index)` in its steps, and a migration makes and drops the indexes the schema gains and loses.

Raw SQL reads a vector column as the database gives it: text on SQLite and Postgres, bytes on MySQL and MariaDB (write `VECTOR_TO_STRING(embedding)` or `VEC_ToText(embedding)` there).

## Indexes

The compiler reads every query of the program, so it knows which indexes they need: each table gets them when the program first uses its database, on SQLite, Postgres, MySQL, MariaDB and MongoDB. Redis needs none: it keeps a set of ids for each value of every plain column. Nothing is written for it.

- A query's index holds the columns it compares with `==` (or reads with `contains` on a list of values, or compares with `none`), then the columns of its `order_by`, or else one column it compares with `<`, `<=`, `>` or `>=`. `Task.filter(Task.team == team && Task.status == "open").order_by(Task.created)` gives an index on `(team_id, status, created)`.
- The columns of an `order_by` keep their directions, so that the database sorts nothing: `order_by(Project.position, Project.created_at.descending())` gives `(position, created_at DESC)`. An index is read backwards too, so when every column goes the same way (`order_by(Post.published.descending(), Post.created.descending())`) its columns are all ascending, and `(position, created_at DESC)` also serves `order_by(Project.position.descending(), Project.created_at)`.
- A column that may be `none` sorts its `none` rows first going up and last going down on every database. Postgres puts `NULL` the other way unless told, so there the index says where they go, as the order does: `order_by(Task.due, Task.title.descending())` on a `due: Int?` gives `(due NULLS FIRST, title DESC)`, which serves that order and the opposite one with no sort.
- One index serves every query whose `==` columns it starts with, in any order, followed by its order: the query above's index also serves `Task.filter(Task.status == "done" && Task.team == team)` and `Task.filter(Task.team == team)`, so they make none of their own. The compiler orders an index's columns so that it serves as many queries as it can.
- A query comparing `id`, a `unique` column or a unique key's columns with `==` needs no index: the database has one already.
- `||` gives an index for each side, when each side narrows the table: a side with only a text match (`contains`, `starts_with`...) reads every row anyway, so the other side gets none. Text matches, `!=` and `!` make no index, since an ordinary one would not help them.
- Every reference column is indexed: deleting the row it refers to reads it, and so do queries through it. The link tables of [many-to-many relations](#many-to-many-relations) and the tables of [translated columns](#translated-columns) get the indexes their queries need too.
- Rows come in the order of an `order_by` only: without one, the database picks, and an index can change its pick (an `||` read through two indexes, for example). Sort the rows whose order matters.
- A query is read as one chain of calls: `Task.filter(...).order_by(...).limit(10)`. A query kept in a variable and narrowed later gives an index for each part.
- A call of a function whose body is one query chain is read as the start of its caller's chain: with `fun projects_in_order() -> Project.Query { Project.order_by(Project.position, Project.created_at.descending()) }`, `projects_in_order().filter(Project.featured).limit(3)` gives one index, `(featured, position, created_at DESC)`. The caller's `order_by`, if it has one, replaces the function's. A function the program never calls counts as its own query.

[Raw SQL](#raw-sql) is not read, so a column can be marked to be indexed whatever the queries are:

```destrier check
from sql import sqlite

database Shop on sqlite(":memory:") {
    table Item {
        code: String (index)
        price: Float
    }
}
```

The indexes are named `dst_`, the table's name, then the columns', each descending one followed by `desc` (`dst_task_team_id_status_created`, `dst_project_position_created_at_desc`), and are only ever added: a program never drops one, since another program using the same database may need it. `dst migrate` lists the indexes named so that the program no longer uses, with the statement dropping each, for you to run when no program needs it:

```text
Shop: index dst_task_status_created of table task is not used by this program; to drop it: DROP INDEX "dst_task_status_created"
```

The schema check ignores indexes, so adding them never makes a database differ from its declaration, and a migration does not list them. An index that cannot be made is said on standard error, and the program goes on without it. On MySQL and MariaDB a `TEXT` column (a `String` that is not `unique`) is indexed by its first 191 characters, which keeps four of them within InnoDB's limit; on MySQL the index a reference gets replaces the one the server makes for it. On a large table, making an index takes a while and holds writes to the table (on Postgres, it is not made `CONCURRENTLY`), so deploy a program with new queries when the table can wait, or make the index yourself first under its name: a program finds it there and leaves it.

## Raw SQL

`Shop.query(sql)` runs a statement that gives rows, and `Shop.execute(sql)` one that changes them:

```destrier
from sql import sqlite, SqlError

database Library on sqlite(":memory:") {
    table Author {
        name: String
    }
    table Book {
        author: Author on delete cascade
        title: String
        pages: Int
    }
}

fun run() -> Unit ! SqlError {
    tolkien = Author.create("Tolkien")!
    Book.create(tolkien.id, "The Hobbit", 310)!
    Book.create(tolkien.id, "Silmarillion", 365)!
    minimum = 300
    rows = Library.query("SELECT a.name AS author, count(*) AS books, sum(b.pages) AS pages FROM book b JOIN author a ON a.id = b.author_id WHERE b.pages > {minimum} GROUP BY a.name")!
    for row in rows {
        print("{row.author}: {row.books} books, {row.pages ?? 0} pages")
    }
    changed = Library.execute("UPDATE book SET pages = pages + {10} WHERE title LIKE {"The %"}")!
    print("{changed} changed")
}

run()!
```

```text output
Tolkien: 2 books, 675 pages
1 changed
```

- The SQL must be a string literal: the compiler reads it. Like any string, it may span lines. Each `{value}` in it becomes a bound parameter, never SQL text, so SQL injection cannot happen.
- `query` gives a `List` of rows whose fields are the statement's columns, with the types the schema gives them: `a.name` is a `String`, `count(*)` an `Int`, `sum(b.pages)` an `Int?` (a sum of no rows is `NULL`). A column that is not a plain column needs a name: `count(*) AS books`. Each `{value}` must have the type the SQL expects there. A `Date` or `Instant` column gives a `Date` or an `Instant`, and so do `CURRENT_DATE` (a `Date`), `CURRENT_TIMESTAMP` and `now()` (an `Instant`), SQLite's `date(...)` and `datetime(...)` (optional), and `CAST(x AS DATE)` or `AS TIMESTAMP`.
- `execute` gives the number of rows changed.
- The compiler reads `SELECT`, `INSERT`, `UPDATE` and `DELETE` (with `WITH` and `WITH RECURSIVE`, joins, subqueries, window functions, `UNION`, `RETURNING`, `ON CONFLICT` and the common functions). Anything else needs the list of tables it may change, which the compiler then trusts: `Shop.execute("VACUUM", tables = [])`, `Shop.execute("DELETE FROM ...", tables = [Order])`. Without it, such a statement is a compile error.

At run time, SQLite checks every statement against the tables the compiler expected it to reach, and fails one that reaches another (which would mean the database does not match the schema). Postgres, MySQL and MariaDB are checked once, against their catalogs, when the program connects.

## Effects run in order per table

Each table of each database is an effect target, like a file. Reads of a table may run at the same time as other reads of it; a write waits for every earlier read and write of the table, and later reads wait for it. Statements on different tables run at the same time. What a statement reaches includes what follows from the schema: deleting a user also writes the orders that cascade, a trigger's statements count as part of the statement that fires it, reading a view reads its tables, and a query through references reads the tables referred to.

`dst graph` shows them: `table Shop.user (read)`, `table Shop.order`.

## Atomic blocks are transactions

Inside `atomic { }`, the statements on a database run in one transaction: committed when the block ends, rolled back if it fails, along with its prints and files (see the [tutorial](../tutorial.md)). An `atomic` block inside another is a savepoint.

```destrier
from sql import sqlite, SqlError

database Bank on sqlite(":memory:") {
    table Account {
        owner: String unique
        balance: Int
    }
}

fun transfer(from: String, to: String, amount: Int) -> Unit ! SqlError {
    atomic {
        source = Account.get(Account.owner == from)!
        target = Account.get(Account.owner == to)!
        source.with(balance = source.balance - amount).save()!
        target.with(balance = target.balance + amount).save()!
    }
}

fun run() -> Unit ! SqlError {
    Account.create("ana", 100)!
    Account.create("ben", 20)!
    transfer("ana", "ben", 30)!
    match transfer("ana", "nobody", 10) {
        Failure(problem) => print("refused: {problem}")
        _ => print("done")
    }
    print(Account.get(Account.owner == "ana")!.balance)
}

run()!
```

```text output
refused: Bank: no account matches
70
```

Two programs (or two threads) running `atomic` blocks on the same rows at once get what running them one after the other would give. SQLite lets one writing transaction run at a time; a block that only reads a database (as far as the compiler can follow its calls) reads one snapshot of it instead, alongside the others, which gives the same as running it alone. Postgres runs the block's transaction `SERIALIZABLE`, or `SERIALIZABLE READ ONLY DEFERRABLE` when the block only reads the database: such a block may wait a moment for a snapshot no running writer can make wrong, then reads it without the bookkeeping serializable transactions keep, so it never conflicts and never makes another conflict. When a block that writes conflicts with another (it read rows another changed meanwhile), the block runs again from its start, after a short random pause, and the retry runs alone, holding the others back until it ends. Nothing the block did is visible before it ends (its prints and files are held), so a block that ran again cannot be told from one that ran once. After five tries, the conflict fails the block with a `SqlError`, like any other failure. Only the outermost `atomic` block runs again; a block inside another is part of its try. A block that finds Postgres out of room for that bookkeeping ("out of shared memory", SQLSTATE 53200) runs again the same way. MySQL and MariaDB also run the block `SERIALIZABLE`, with a deadlock as the conflict (see [MySQL and MariaDB](#mysql-and-mariadb)). A statement that fails inside a block (a `unique` column already taken, a check) is undone alone, on both databases: the block may let the failure go (with `match`) and go on, and its other writes are committed. On Postgres, a plain `SELECT` is the exception, as it writes nothing and is not wrapped in a savepoint: when one fails and the block lets the failure go, the transaction is over, so the block's later statements fail at once with that same failure, and so does its commit, rather than dropping its writes silently.

An `atomic` block may use only one database, since two databases cannot commit together: one that uses two is a compile error. When the block also writes files, the database commits first, then the files are put in place.

## Migrations

A migration changes the schema of a database that already has data. Migrations are Destrier files, written by `dst migrations make` and kept with the program's code: the files of the database `Shop` declared in `app.dst` are in the folder `migrations/Shop/` next to `app.dst`, and are applied in the order of their names.

```text
dst migrations make app.dst              # write the migrations the declaration needs
dst migrations make --name emails app.dst
dst migrate app.dst                      # apply the pending migrations, then stop
```

### Writing them

`dst migrations make` replays the migrations that exist, compares what they lead to with the declaration, and writes the steps that take one to the other. Its first file creates everything:

```destrier file=migrations/Shop/0001_initial.dst
// Written by `dst migrations make`.

migration Shop {
    create table User {
        name: String
        email: String unique
    }
}
```

It cannot tell a renamed table or column from one dropped and another added, so it asks, on the terminal, about each table that is gone while another appeared, and each column that is gone while another of the same type appeared. The files are ordinary source: read them, change them, commit them. They are checked when the program is compiled: a declaration that is not what its migrations lead to is a compile error naming the difference, so a change of schema cannot be forgotten.

A migration lists steps, then may end with a `data` block:

| Step | |
| --- | --- |
| `create table T { fields }` | a new table, written like in the declaration |
| `destructive drop table T` | |
| `rename table T to U` | |
| `add T.c: Type [= default] [unique] [after b]` | a new column, at the end of the table or after `b` |
| `destructive drop T.c` | |
| `rename T.c to d` | |
| `move T.c after b` | changes only the order of the columns, which the class of rows follows |
| `change T.c: Type [= default] [unique]` | what a column allows: optional or not, its default, `unique`, its reference's delete rule |
| `create view V { "SQL" }`, `drop view V` | |
| `create trigger t ... { "SQL" }`, `drop trigger t` | written like in the declaration |

**Destructive steps.** A step that loses data is marked `destructive`; one that is not marked is a compile error. `dst migrations make` writes the word itself: it is there so that a reviewer sees what goes.

**Data.** A `data { }` block is Destrier code that runs after the steps, in the same transaction. It sees the tables as they are at that point of the history, not as they are declared now, so an old migration keeps compiling when the schema moves on. It may use the table functions and raw SQL of its database (`Shop.query`, `Shop.execute`), and gives up the migration with a `SqlError` passed up by `!`.

**Expand, then contract.** Changing a column that has rows can lock the table for a long time, or fail on rows that do not fit. So `dst migrations make` splits such a change into small files that run one after the other:

1. expand: the new column is added optional (`Int?`), which needs no rewrite of the table;
2. backfill: a `data` block gives every existing row its value;
3. contract: the column is made required (`change User.age: Int`), and what is no longer declared is dropped.

For a new required column without a default, the backfill gives the rows a value it cannot guess, with one `update`: it writes `TODO_age`, which does not compile until it is replaced. A changed type is a new column `age_new` filled from the old one (converted when the conversion is plain, such as `Int` to `Float` or anything to `String`; otherwise another `TODO_` value), then the old column dropped and the new one renamed.

```destrier file=migrations/Shop/0002_add_user_age.dst
// Written by `dst migrations make`.
// Expand: new columns start optional; the files after this one fill and tighten them.

migration Shop {
    add User.age: Int?
}
```

```destrier file=migrations/Shop/0003_add_user_age_backfill.dst
// Written by `dst migrations make`.
// Backfill: gives the rows that exist their values. Replace each TODO_ value.

migration Shop {
    data {
        // The rows that exist all get the same age, in one statement.
        // For a value of each row's own, compute it from its columns
        // (`age = User.other + 1`) or save the rows one by one.
        User.filter(User.age == none).update(age = 18)!
    }
}
```

```destrier file=migrations/Shop/0004_add_user_age_contract.dst
// Written by `dst migrations make`.
// Contract: makes the new columns required and drops what is no longer declared.

migration Shop {
    change User.age: Int
}
```

### Applying them

`dst migrate app.dst` applies, in order, the migrations each database of the program has not had, and prints each one. Each file is one transaction: when a step or its `data` block fails, that file is undone and the files after it are not applied. On Postgres a lock makes two `dst migrate` at once take turns; on SQLite the transaction does. A change SQLite cannot make in place is made by building the table again and copying its rows, with references checked at the end.

A database declared with `migrate on open` applies its pending migrations itself, before the program's first statement runs:

```destrier
from sql import sqlite, SqlError

database Shop on sqlite(":memory:") {
    migrate on open
    table User {
        name: String
        email: String unique
        age: Int
    }
}

User.create("Ana", "ana@example.com", 31)!
print(User.count()!)
```

```text output
1
```

A database records the migrations it has had in a table of its own, `destrier_migration`, by name only. When a program first uses a database:

- a database holding none of the declared tables is created as declared, and every migration is recorded as had (their `data` blocks do not run: there are no rows);
- otherwise it must have had exactly the program's migrations. With some still to apply, each statement fails with a `SqlError` saying to run `dst migrate`; with a migration the program does not know (the database was migrated by a newer program), it fails too, so that an old program never writes to a newer schema;
- a database made before its first migration existed, which matches that first migration, is given it as had by `dst migrate` rather than created again.

Only names are compared: once a migration has been applied, changing its file changes nothing for that database. A migration cannot be undone; a mistake is fixed by a new one.

## Errors

Every failure is a `SqlError`:

```destrier check
class SqlError {
    database: String
    message: String
}
```

Its `to_string()` is `"database: message"`, with the database's own message: `Shop: UNIQUE constraint failed: user.email` on SQLite, `Shop: duplicate key value violates unique constraint "user_email_key" (Key (email)=(a@x.com) already exists.)` on Postgres, `Shop: Duplicate entry 'a@x.com' for key 'user.email' (error 1062)` on MySQL. A database that cannot be reached or does not match its schema fails each statement that uses it with a `SqlError`, too.

## Not in this version

- Undoing a migration: a mistake is fixed by a new migration.
- Column types beyond those in the table above (times of day, bytes, JSON), and keys other than `id`.
- Changing a vector column's size in a migration: add a new column instead. Half-precision and sparse vectors.
- Reading per-row queries together beyond `Table.column == row.field` (ranges, values computed from the row): those are compile errors inside a `for` loop over rows, and not checked for rows reached otherwise (a helper called with one row).
- Translated enums and references, and removing one language of a row's translated values (`translate` and `save` add and change languages; raw SQL can delete from the translation table).
- Functions and conversions (`to_float()`, `length()`) in `update` values: write them in raw SQL with `execute`.
- Sorting by the rows of a relation (`order_by(Project.technologies.name)`), and relations in `update` values.
