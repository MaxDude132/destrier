# Testing

A test is a function marked `@test`. `expect(condition)` checks something inside it, and `dst test` runs every test of the project, each in its own process, several at once.

```destrier check
class Money {
    cents: Int

    fun to_string() -> String {
        "{self.cents} cents"
    }
}

fun add(a: Money, b: Money) -> Money {
    Money(cents = a.cents + b.cents)
}

@test
fun adds_two_prices() {
    total = add(Money(cents = 150), Money(cents = 250))
    expect(total.cents == 400)
    expect(total.to_string() == "400 cents")
}
```

```text
$ dst test
running 1 test from 1 file
ok    prices.dst  adds_two_prices (3 ms)

1 test: 1 passed, 0 failed (4 ms)
```

## Writing tests

- `@test` goes on a top-level function that takes no parameters. It may sit in any `.dst` file, next to the code it tests, and may call the file's `private` functions. `dst run` and `dst build` leave tests alone: they are plain functions that nothing calls.
- A test that can fail is written `-> () ! E`: a failure passed up with `!` ends the test as failed, and is shown with its `to_string`. The error type must be printable for that, as for `!` at the top of a script.
- There is no fixture system: setup is a function the test calls (`shop = sample_shop()!`). Values cannot change, every test runs in a process of its own and gets fresh databases, so there is nothing to undo after a test.

## `expect`

`expect(condition)` is built in. When the condition is false, the program reports where the check is and what it says, then **goes on**: one run shows every failed check of a test, not only the first. The test (or any program using `expect`) then ends with code 1.

When the condition is a comparison (`==`, `!=`, `<`, `<=`, `>`, `>=`) whose two sides can be printed, both are shown, text in quotes. Each side is computed once:

```destrier fails
fun total(prices: List<Int>) -> Int {
    prices.fold(0, add)
}

fun add(sum: Int, price: Int) -> Int {
    sum + price
}

expect(total([1, 2]) == 4)
expect("ab".length() >= 3)
expect(total([]) > 0 && total([1]) > 0)
print("still running")
```

```text output
expect failed: example.dst:9:1: expect(total([1, 2]) == 4)
  left:  3
  right: 4
expect failed: example.dst:10:1: expect("ab".length() >= 3)
  left:  2
  right: 3
expect failed: example.dst:11:1: expect(total([]) > 0 && total([1]) > 0)
```

Other conditions show only the check as written. `expect` takes a `Bool`. Lists, maps and sets compare with `==` and are shown when their items can be printed: `expect(names.sorted() == ["Ada", "Ben"])`.

## Running tests

```text
dst test                       # every test in the .dst files below the current folder
dst test shop/                 # below a folder
dst test shop/prices.dst       # in one file
dst test --match refund        # only tests whose name or file contains "refund"
dst test --jobs 1              # one at a time (default: one per core)
```

Folders named `migrations`, `target` and `node_modules`, and hidden ones, are skipped. `dst test` writes one program that imports every test found, compiles it once, and runs it once per test, in a process of its own, as many at once as `--jobs` says. Module paths start from the same folder whichever tests are asked for, so `dst test tests/prices.dst` finds what `dst test` finds: the current folder, or the project's (the nearest with a `destrier.toml`) when the tests are in another project. If modules the tests import are not found from there, they are looked for from the folder given and the ones above it. The statements of a script holding tests do not run.

Each test prints a line as it ends, `ok` or `FAIL`. Then, for each failed test, why it failed and what it printed (standard output, then standard error); a test that passes stays quiet. The last line counts them, and `dst test` exits with code 1 if any failed.

```text
FAIL  shop/prices.dst  refunds (2 ms)

---- shop/prices.dst  refunds ----
expect failed: shop/prices.dst:31:5: expect(refund.cents == 150)
  left:  140
  right: 150
output:
  refunding order 7

12 tests: 11 passed, 1 failed (0.4 s)
```

A test fails when a check failed, when it failed with `!` (`the test failed: <the error>`), or when it panicked (`the test panicked: <message>`): since each test has its own process, a panic or a crash ends only that test.

## Databases

Under `dst test`, every `database` block a test uses is a **fresh, empty database of the kind it declares**, made for that test alone. Its tables are created from the declaration on first use, as for any empty database, so the test starts with the schema its migrations lead to.

- **SQLite**: a file in a temporary folder of the test, whatever path the block names. `sqlite(":memory:")` is already fresh in every process and stays as it is. The project's own database file is never opened.
- **Postgres**: a database made on the server the block's URL names, `dst_test_<process>_<time>_<name>`, which the test uses in place of the URL's own, and which is dropped (`WITH (FORCE)`) when the test's process ends. The URL's user needs the right to create databases (`CREATEDB`); Postgres 13 or newer.

So tests may create, change and delete rows freely, and run at the same time without seeing each other's.

## Testing a web server

`app.test(request)` answers a request without a network, so a server's routes test like any function:

```destrier check
from server import Server
from http import Request

app = Server(title = "Shop")

@app.get("/hello/{name}")
fun hello(name: String) -> String {
    "Hello, {name}"
}

@test
fun says_hello() {
    answer = app.test(Request.get("/hello/Ada"))
    expect(answer.status == 200)
    expect(answer.body == "Hello, Ada".to_bytes())
}

@test
fun answers_404_elsewhere() {
    expect(app.test(Request.get("/nowhere")).status == 404)
}
```
