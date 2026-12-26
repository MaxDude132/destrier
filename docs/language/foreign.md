# Calling C libraries

A `foreign` block declares functions of a C library. Each becomes an
ordinary Destrier function: it can be imported, passed by name and called
like any other, and `dst build` links the library.

```destrier
foreign "m" {
    pure fun cosine(x: Float) -> Float = "cos"
    pure fun square_root(x: Float) -> Float = "sqrt"
}

print(cosine(0.0)!)
print(square_root(2.0)!)
```

```text output
1.0
1.4142135623730951
```

The string after `foreign` names the library, and the string after `=` the C
function, which can be left out when it is the Destrier name. Nothing reads the
library's C headers: the declaration is the only description of the function,
so it must match the C one exactly. A wrong declaration is not caught; it calls
the function with the wrong values, or crashes the program. That is the one
unsafe place in Destrier, and `foreign` marks it.

## Types

A declaration is written with C types, sized so that the call is right on every
machine. The program passes and receives Destrier values:

| In the declaration | C type | Seen as |
| --- | --- | --- |
| `Int8`, `Int16`, `Int32`, `Int64` | `int8_t` ... `int64_t` | `Int` |
| `UInt8`, `UInt16`, `UInt32`, `UInt64` | `uint8_t` ... `uint64_t` | `Int` |
| `Size` | `size_t` | `Int` |
| `Float32`, `Float` | `float`, `double` | `Float` |
| `Bool` | `bool` | `Bool` |
| `String` | `const char *` | `String` |
| `Pointer` | `void *` | `Pointer` |
| a handle's name | `void *` | the handle |
| a struct's name | the struct, by value | the struct's class |
| `List<Int32>`, `List<Pointer>`... | a pointer to an array | `List<Int>`, `List<Pointer>`... |
| a callback's name | a function pointer | a function |

Use `Int32` for C's `int` and `Int64` for `long` on 64-bit Linux and macOS. A
`String` is given to C as UTF-8 text ending with a NUL byte, and text C gives
back is copied: C keeps what it returned. A function without `->` returns
nothing (`void`).

`?` after `String`, `Pointer` or a handle lets a null pointer through: as an
argument, `none` is passed as `NULL`; as a result, `NULL` gives `none`.

```destrier
foreign "c" {
    fun environment(name: String) -> String? = "getenv"
}

print(environment("SURELY_NOT_SET")! ?? "not set")
```

```text output
not set
```

## Every call can fail

A foreign function gives `T ! ForeignError`. A call fails, without reaching C,
when an `Int` does not fit in its C type or text holds a NUL character (which
C would take as its end), and, after C returns, when the function left `errno`
set or returned a null pointer where the declaration has no `?`. `errno` is
cleared before each call.

```destrier
foreign "c" {
    fun open_file(path: String, flags: Int32) -> Int32 = "open"
    pure fun uppercase(character: Int32) -> Int32 = "toupper"
}

match open_file("/surely/not/here", 0) {
    Failure(error) => print(error)
    descriptor => print(descriptor)
}
match uppercase(99999999999) {
    Failure(error) => print(error)
    character => print(character)
}
```

```text output
open: No such file or directory
toupper: 99999999999 does not fit in a C Int32
```

`ForeignError` has the C function's name (`function`), a `message`, and the
`errno` value (`code`, 0 when the failure is not one). Some C functions set
`errno` even when they succeed; their calls fail too, so check what the
library documents and, when needed, wrap the call in a function that reads the
result itself. Error codes a function returns (a negative number, say) are
plain results: check them in a small Destrier function that fails with your own
error.

## Pointers and handles

A `Pointer` is a raw address (`pointer.address`, an `Int`) that Destrier never
frees: use it for pointers C keeps owning, or that the program frees itself
with the library's function.

A pointer the program owns is better declared as a `handle`, with the C
function that frees it. A handle is a type of its own; Destrier gives its
pointer to that function after the handle's last use, like any value it stops
needing, or when a `with` block closes it. Using a handle after `close()`
fails the call instead of giving C freed memory.

```destrier file=native/counter.c
#include <stdlib.h>

typedef struct Counter { long value; } Counter;

Counter *counter_new(long start) {
    Counter *counter = malloc(sizeof *counter);
    counter->value = start;
    return counter;
}

long counter_add(Counter *counter, long amount) {
    return counter->value += amount;
}

void counter_free(Counter *counter) {
    free(counter);
}
```

```destrier
foreign "./native/counter.c" {
    handle Counter = "counter_free"
    fun counter(start: Int64) -> Counter = "counter_new"
    fun add(counter: Counter, amount: Int64) -> Int64 = "counter_add"
}

with counter = counter(40)! {
    print(add(counter, 2)!)
}
```

```text output
42
```

A handle can't be made with its class's name, only received from a foreign
function. Copies of it (`counter.with()`) share the pointer, which is freed
once all of them are done.

## Structs, lists and callbacks

`struct Name { field: CType, ... }` declares a C struct, passed and given by
value. The program sees a class with those fields, of the Destrier types of
their C types: `Point(x = 1.0, y = 2.0)`, `point.x`. A field is a number,
`Bool` or `Pointer`; a number C's field can't hold fails the call, as an
argument would.

`List<Int32>` (or any other number type, or `Pointer`) takes a list, copied into a C array
for the call and freed after it; what C writes into the array is not copied
back. C gets no length with an array: pass it as another argument. A C
function can't give a list.

`callback Name(parameter: CType, ...) -> CType` declares the type of a C
function pointer. A parameter of that type takes a Destrier function of the
matching types, by name: C calls it while the foreign call runs, on the same
thread, and the function's effects count as the call's. A callback takes
numbers, `Bool`, `String` (copied, `""` for a null pointer) or `Pointer`, and
gives a number, `Bool` or `Pointer`, or nothing. When it gives a number C's
type can't hold, C gets 0 for it and every later call of it, and the foreign
call fails saying why. A callback may call foreign functions itself.

```destrier file=native/geometry.c
#include <stddef.h>
#include <stdint.h>

typedef struct Point { double x; double y; } Point;

Point middle(Point a, Point b) {
    Point found = {(a.x + b.x) / 2, (a.y + b.y) / 2};
    return found;
}

int64_t total(const int32_t *values, size_t count) {
    int64_t sum = 0;
    for (size_t index = 0; index < count; index++) {
        sum += values[index];
    }
    return sum;
}

int64_t sum_with(int32_t count, int64_t (*each)(int32_t)) {
    int64_t sum = 0;
    for (int32_t number = 1; number <= count; number++) {
        sum += each(number);
    }
    return sum;
}
```

```destrier
foreign "./native/geometry.c" {
    struct Point { x: Float, y: Float }
    callback Each(number: Int32) -> Int64
    pure fun middle(a: Point, b: Point) -> Point
    pure fun total(values: List<Int32>, count: Size) -> Int64
    fun sum_with(count: Int32, each: Each) -> Int64
}

fun square(number: Int) -> Int {
    number * number
}

found = middle(Point(x = 0.0, y = 0.0), Point(x = 3.0, y = 4.0))!
print("{found.x} {found.y}")
numbers = [1, 2, 3, 40]
print(total(numbers, numbers.length())!)
print(sum_with(4, square)!)
```

```text output
1.5 2.0
46
30
```

C's own `qsort` takes a callback with `Pointer`s to the elements:
`callback Compare(a: Pointer, b: Pointer) -> Int32` and `fun sort(base:
Pointer, count: Size, width: Size, compare: Compare) = "qsort"`.

## Output parameters

Many C functions return a status and write what they made through a pointer
they are given: `int open(const char *name, Database **database)`. Declare
such a parameter `out`, with the type of what is written. The call does not
take it: it gives a struct of the block, with a field of its name and type for
each `out` parameter, and a field `result` for what the C function returns
(left out when it returns nothing).

```destrier file=native/shelf.c
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>

typedef struct Book { int64_t pages; } Book;

// Gives 0 and a book, or 1.
int32_t book_open(int64_t pages, Book **book) {
    if (pages <= 0) {
        return 1;
    }
    *book = malloc(sizeof **book);
    (*book)->pages = pages;
    return 0;
}

int64_t shelf_pages(Book *const *books, size_t count) {
    int64_t total = 0;
    for (size_t index = 0; index < count; index++) {
        total += books[index]->pages;
    }
    return total;
}

void book_close(Book *book) {
    free(book);
}
```

```destrier
foreign "./native/shelf.c" {
    struct Opened { result: Int32, book: Pointer }
    fun open(pages: Int64, out book: Pointer) -> Opened = "book_open"
    fun pages(books: List<Pointer>, count: Size) -> Int64 = "shelf_pages"
    fun close(book: Pointer) = "book_close"
}

fun opened(pages: Int) -> Pointer ! ForeignError {
    made = open(pages)!
    if made.result != 0 {
        fail ForeignError("book_open", "no book of {pages} pages", made.result)
    }
    made.book
}

books = [opened(120)!, opened(80)!]
print(pages(books, books.length())!)
print(open(0)!.result)
for book in books {
    close(book)!
}
```

```text output
200
1
```

What C does not write is 0, `false` or a null pointer. An `out` parameter is a
number, `Bool` or `Pointer`. An array that C fills is not one: give C memory
of its own (`malloc`) and read it with a small C function.

## Order and threads

Destrier runs code as soon as its inputs are ready. Calls into one library
are effects on one target: they run one after another, in the order written,
while other effects and other libraries run alongside, as most C libraries
expect. Separate requests of a web server are separate runs, though, and may
call a library at the same time: a library used by a server must allow that.

`pure fun` declares a function without effects, such as `cos`: its calls run as
soon as their arguments exist, on any thread, in any order. Declare a function
`pure` only when it neither changes nor reads anything another call can change.
A function that reads memory through a pointer is not pure, since a later
call may free it.

Calls into two different blocks are not ordered with each other. Declare the
functions that share memory in one block: `malloc` and `free` from C's library
declared beside the functions that read the memory (any block may name a
function of the C library), so that a `free` never runs before a read written
above it.

A handle's release function runs when the handle is no longer used, wherever
that is: it is not ordered with the library's other calls.

## Libraries and building

The string after `foreign` is one of:

- a library name: `"m"`, `"sqlite3"`, linked as `-lm`, `-lsqlite3` from the
  system's library folders;
- a C file, `"./native/blur.c"`, compiled with the program;
- a library file, `"./lib/libblur.a"` or `"./lib/libblur.so"`, linked as it is.

Paths are relative to the file holding the block. `DESTRIER_LIBRARY_PATH`
adds folders (separated by `:`) to search for libraries, also when the program
runs. `CC` picks the C compiler, as for the runtime.

A page built for the browser (`dst build --target web`) cannot call C: keep
foreign blocks in files that only the server imports.
