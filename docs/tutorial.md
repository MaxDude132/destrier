# A tour of Destrier

This tutorial walks through Destrier from installing the compiler to splitting a program into modules. Every example is a whole program that you can paste into a file and run with `dst run`; the output shown under it is what it prints. (The repository's tests run every example in this folder, so they stay correct as the compiler changes.)

Destrier's ideas in one paragraph: code reads top to bottom, but it runs in parallel. Every computation starts as soon as the values it needs exist, and effects on the same target (the console, one file, one URL) still happen in the order they are written. Nothing can be changed after it is made. Types are shapes, checked when the program is compiled. A value that may be missing is a `T?`, a value that may have failed is a `T ! E`, and the compiler makes you handle both. There is no `null`, there are no exceptions, and there is no `async`.

1. [Install the compiler](#install-the-compiler)
2. [Hello, world](#hello-world)
3. [Bindings](#bindings)
4. [Functions](#functions)
5. [Lists and loops](#lists-and-loops)
6. [Classes and shapes](#classes-and-shapes)
7. [Enums](#enums)
8. [Match](#match)
9. [Missing values: `T?`](#missing-values-t)
10. [Failures: `T ! E`](#failures-t--e)
11. [Automatic concurrency](#automatic-concurrency)
12. [Atomic blocks](#atomic-blocks)
13. [Resources: `with`](#resources-with)
14. [Modules](#modules)
15. [Where to go next](#where-to-go-next)

## Install the compiler

Install `dst` with the install script, or build it from source: [Installing Destrier](getting-started/installing.md) has both. The short version:

```sh
curl -fsSL https://raw.githubusercontent.com/MaxDude132/destrier/main/install.sh | sh -s -- --nightly
dst --help
```

`dst` needs a C compiler (`cc`), which it uses to link every program.

## Hello, world

Write this in `hello.dst`:

```destrier
print("Hello, world")
```

```text output
Hello, world
```

Run it with `dst run hello.dst`, which compiles the program to a temporary native executable and runs it. `dst build hello.dst` writes the executable next to the file instead (`./hello`).

A file is a script: its top-level statements are the program. There is no `main` function, and functions and classes may be declared anywhere in the file, before or after the code that uses them.

The other commands you will use while learning:

| Command | What it does |
| --- | --- |
| `dst check file.dst` | Type checks the program and prints the type inferred for every binding |
| `dst graph file.dst` | Prints what each statement waits for (see [Automatic concurrency](#automatic-concurrency)) |
| `dst format file.dst` | Rewrites the file in the one Destrier style |
| `dst lsp` | The language server, for editors (see [Editors](tools/editors.md)) |

## Bindings

`name = value` binds a name to a value. There is no `let`, `var` or `const`: every binding is immutable, and no value can ever change.

```destrier
name = "Ada"
born = 1815
age = 2026 - born
print("{name} would be {age}")          // `{...}` puts any expression in a string
print("Next year: {age + 1}")
pi = 3.14159
print(pi * 2.0)                         // Int and Float never mix silently
print(age.to_float() * pi)
loud = true
print(!loud && age > 100)
```

```text output
Ada would be 211
Next year: 212
6.28318
662.87549
false
```

Since nothing changes, a name cannot be bound twice while it is still in scope. Pick a new name instead; the compiler rejects the second binding:

```destrier error
count = 1
count = count + 1
```

```text output
error: `count` is already bound
 --> example.dst:2:1
  |
2 | count = count + 1
  | ^^^^^ bound again here
1 | count = 1
  | ^^^^^ first bound here
  = help: bindings never change, so a name still in scope cannot be bound again; choose a new name

1 error found in example.dst
```

The basic types are `Int` (whole numbers of any size: they never overflow), `Float`, `Bool`, `String` and `Unit` (no meaningful value). Comments are `// to the end of the line` and `/* between markers */`.

A string may span lines: it holds its line breaks and indentation as written. Inside one, `\n` is a line break, `\r` a carriage return, `\t` a tab, `\"` a quote, `\\` a backslash and `\{` a brace. A raw string, `r"..."`, keeps its text exactly as written, with no escapes and no interpolation: `r"C:\new\{draft}"` (`r#"..."#` may also hold `"`). It is the way to write [regular expressions](library/regex.md).

```destrier
name = "Ada"
print("Dear {name},
  see you soon.")
```

```text output
Dear Ada,
  see you soon.
```

## Functions

A function declares the type of each parameter and, unless it returns nothing, its return type. The last expression of the body is the value returned; `return` leaves early.

```destrier
fun area(width: Float, height: Float) -> Float {
    width * height
}

fun greet(name: String) {
    print("Hello, {name}")
}

fun sign(number: Int) -> String {
    if number < 0 {
        return "negative"
    }
    if number == 0 { "zero" } else { "positive" }
}

greet("Max")
print(area(2.0, 3.5))
print(area(width = 1.5, height = 2.0))   // named arguments
print(sign(-4))
```

```text output
Hello, Max
7.0
3.0
negative
```

`if` is an expression, and so are `match`, `for` and blocks. Calls may name their arguments; positional ones come first.

Functions are values. Pass one by name where a function type such as `(Int) -> Int` is expected. Built-in functions and methods are values too: `[1, 2].map(print)`, `words.filter("destrier".contains)`, and a method of a basic type taken from the type is a function taking the value first: `numbers.map(Int.to_string)`. There are no anonymous lambdas: declare a small function inside the body instead. A local function can read the bindings around it, so it works as a closure.

```destrier
fun square(number: Int) -> Int {
    number * number
}

fun apply_twice(transform: (Int) -> Int, value: Int) -> Int {
    transform(transform(value))
}

fun scale(numbers: List<Int>, factor: Int) -> List<Int> {
    fun times_factor(number: Int) -> Int { number * factor }
    numbers.map(times_factor)
}

fun text(number: Int) -> String {
    "{number}"
}

print(apply_twice(square, 3))
print(scale([1, 2, 3], 10).map(text).join(", "))
```

```text output
81
10, 20, 30
```

Tail calls never grow the stack, so recursion works as a loop of any length.

## Lists and loops

Lists are written `[1, 2, 3]`. Like everything else they never change: methods such as `append` and `sorted` return a new list. A list prints the way it is written, `[1, 3, 4, 5, 8]`, as long as its items can be printed; `join` turns a list of strings into one string when you want other separators.

```destrier
fun is_even(number: Int) -> Bool { number % 2 == 0 }
fun double(number: Int) -> Int { number * 2 }
fun add(total: Int, number: Int) -> Int { total + number }

numbers = [5, 3, 8, 1]
more = numbers.append(4)
print(numbers)                          // unchanged
print(more.sorted())
print(more.filter(is_even).map(double))
print(more.fold(0, add))
print(more.length())
print(["pear", "fig"].join(" and "))
print(["header"] + ["row 1", "row 2"])  // `+` joins two lists into a new one
```

```text output
[5, 3, 8, 1]
[1, 3, 4, 5, 8]
[16, 8]
21
5
pear and fig
["header", "row 1", "row 2"]
```

There is no `while` loop, since without mutation its condition could never change. Loop with `for` over a list, a map or a range, with list methods, or with recursion. A `for` statement runs at once; a `for` used as a value is a lazy `Generator` that runs when something consumes it, here `.to_list()`:

```destrier
fun text(number: Int) -> String { "{number}" }

for n in 1..=3 {                        // 1..=3 includes 3; 1..3 does not
    print("{n} squared is {n * n}")
}

squares = for n in 1..6 { n * n }       // nothing has run yet
print(squares.to_list().map(text).join(" "))
```

```text output
1 squared is 1
2 squared is 4
3 squared is 9
1 4 9 16 25
```

A `for` over a map goes through its entries in key order, each a `Pair` of the key (`first`) and the value (`second`), as `entries()` gives them:

```destrier
ages = Map("Bo" -> 9, "Ada" -> 36)
for entry in ages {
    print("{entry.first} is {entry.second}")
}
```

```text output
Ada is 36
Bo is 9
```

A list item is read with `items[index]`, which can fail (see [Failures](#failures-t--e)), or with `items.get(index)`, which gives a `T?` (see [Missing values](#missing-values-t)). The [text, lists and numbers reference](library/text-lists-numbers.md) lists every method.

### Items written out: conditions and blocks

An item of a list literal can be an `if` without `else` (its item is there only when the condition holds), a presence check `value? { ... }` (only when the value is there, as in [Missing values](#missing-values-t)), or a `for` (one item per round). Each body gives one item or more:

```destrier
admin = true
guest: String? = "Bo"
team = ["Ada", "Cy"]
everyone = [
    "Max",
    if admin { "Root" },
    guest? { "{guest} (guest)" },
    for name in team { name },
]
print(everyone)
```

```text output
["Max", "Root", "Bo (guest)", "Ada", "Cy"]
```

A block written after a call is the call's last `List` parameter, its lines the items, one per line. Lines that bind a name or declare a local function are not items, and `if`, `?` and `for` work as in a list literal. `name { ... }` with no parentheses calls `name` with the block alone:

```destrier
fun names(first: String, rest: List<String>) -> String {
    ([first] + rest).join(", ")
}

admin = true
team = ["Ada", "Cy"]
print(names("Max") {
    "Ada"
    if admin { "Root" }
    for name in team {
        count = name.length()
        "{name} ({count})"
    }
})
```

```text output
Max, Ada, Root, Ada (3), Cy (2)
```

When the list's item type is a class or an enum with a static `from` taking one value, an item of another type goes through it: with `fun from(text: String) -> Cell` on `Cell`, the item `"plain text"` of a `List<Cell>` is `Cell.from("plain text")`. The same goes for a list written where its type is declared: at the end of a function returning a `List<Cell>`, in a `return`, in `cells: List<Cell> = [...]`, or as a default value. This is how a page writes its text as plain strings ([Pages in the browser](library/browser.md)):

```destrier
enum Cell {
    Text { text: String }
    Number { value: Int }

    fun from(text: String) -> Cell { Cell.Text(text) }
}

fun shown(cell: Cell) -> String {
    match cell {
        Cell.Text { text } => text
        Cell.Number { value } => "#{value}"
    }
}

fun row(name: String, cells: List<Cell>) -> String {
    "{name}: {cells.map(shown).join(" | ")}"
}

print(row("first") {
    "plain text"
    Cell.Number(7)
})
```

```text output
first: plain text | #7
```

## Classes and shapes

A class has fields and methods. Every class gets a constructor taking its fields, positionally or by name. Inside a method, the object is `self`, which is never written as a parameter.

```destrier
class User {
    name: String
    age: Int

    fun greeting() -> String {
        "Hello, {self.name}"
    }

    fun is_adult() -> Bool {
        self.age >= 18
    }

    // No `self` in the body: called on the class, `User.guest()`.
    fun guest() -> User {
        User("Guest", 0)
    }
}

max = User(name = "Max", age = 30)
print(max.greeting())
print(max.is_adult())
older = max.with(age = 31)               // a copy with one field changed
print("{max.age} then {older.age}")
print(User.guest().name)
```

```text output
Hello, Max
true
30 then 31
Guest
```

Fields never change. `with` makes a copy with some fields replaced. There is no inheritance: reuse comes from composition, and from shapes.

A type is a shape: the fields and methods a value must have. Any value with those members fits, whatever class made it. `type` gives a shape a name, and `&` combines two.

```destrier
type Named = {
    name: String
}

class User {
    name: String
    age: Int
}

class Dog {
    name: String
    breed: String
}

fun describe(thing: Named) -> String {
    "This is {thing.name}"
}

print(describe(User(name = "Max", age = 30)))
print(describe(Dog(name = "Rex", breed = "beagle")))
```

```text output
This is Max
This is Rex
```

Passing a value without a `name` field, such as `describe(42)`, is a compile error that says what is missing. A class name used as a type means its shape too, so any value with a `User`'s fields and methods fits `User`.

A shape can take type parameters, given where it is used: with `type Source<T> = { fun next() -> T? }`, a `Source<Int>` is anything with a `next()` giving an `Int?` (see [generics](language/generics.md#generic-shapes)).

A few methods have a special meaning. `to_string()` is what `print` and `"{...}"` use, `equals(other)` is what `==` calls, and `to_bool()` lets a value be an `if` condition. With `equals`, a `compare(other) -> Int` method lets a class be a map key and be sorted (see [classes as keys](library/maps-sets-pairs.md#classes-as-keys)).

```destrier
class Point {
    x: Int
    y: Int

    fun to_string() -> String { "({self.x}, {self.y})" }
    fun equals(other: Point) -> Bool { self.x == other.x && self.y == other.y }
}

origin = Point(0, 0)
print(origin)
print("moved to {origin.with(x = 3)}")
print(origin == Point(0, 0))
```

```text output
(0, 0)
moved to (3, 0)
true
```

Lists, maps and sets compare with `==` item by item, when their items (a map's values) compare with `==`: `[Point(0, 0)] == [origin]` is `true`, and `Map("a" -> 1) == Map("a" -> 2)` is `false`.

Inside a shape, `Self` is the type of the value itself. That is how a shape asks for `==`: `fun equals(other: Self) -> Bool` is met by a class whose `equals` takes its own class, and by `Int`, `Float`, `Bool`, `String` and `Bytes`. Two values of such a shape compare with their class's `equals`, and values of different classes are never equal:

```destrier
type Equatable = {
    fun equals(other: Self) -> Bool
}

class Point {
    x: Int
    y: Int

    fun equals(other: Point) -> Bool { self.x == other.x && self.y == other.y }
}

fun count<T: Equatable>(items: List<T>, wanted: T) -> Int {
    fun matches(item: T) -> Bool { item == wanted }
    items.filter(matches).length()
}

print(count([1, 2, 1], 1))
print(count([Point(0, 0), Point(1, 0)], Point(0, 0)))
```

```text output
2
1
```

`expose` makes the fields and methods of a field part of the class itself, which gives composition the convenience of inheritance:

```destrier
class User {
    name: String

    fun greeting() -> String { "Hello, {self.name}" }
}

class Account {
    expose owner: User
    balance: Int
}

account = Account(owner = User("Ada"), balance = 100)
print(account.greeting())                // account.owner.greeting()
print(account.name)
```

```text output
Hello, Ada
Ada
```

Classes, functions and enums can be generic, with their type parameters declared: `class Box<T> { value: T }`, `fun first<T>(items: List<T>) -> T?`. Calls never write type arguments; the compiler works them out.

### Private fields and methods

`private` before a field or a method keeps it to the file that declares the class, as it does for a declaration (see [Modules](#modules)). Other files cannot read it, call it, name it in a pattern or give it a value.

```destrier file=bank.dst
class Account {
    owner: String
    private cents: Int

    fun deposit(amount: Int) -> Account {
        self.with(cents = self.cents + self.checked(amount))
    }

    fun to_string() -> String {
        "{self.owner} has {self.cents} cents"
    }

    private fun checked(amount: Int) -> Int {
        amount.maximum(0)
    }
}

fun open_account(owner: String) -> Account {
    Account(owner, 0)
}
```

```destrier
from bank import open_account

account = open_account("Ada").deposit(250).deposit(-10)
print(account)
```

```text output
Ada has 250 cents
```

Here `account.cents` in the second file is an error, and so is `Account("Ada", 100)`: only `bank.dst` can give `cents` a value, so every account starts from `open_account`. A private field with a default value can be left out by other files. A private member does not make its class fit a shape.

## Enums

An enum is a closed set of variants, and each variant is a class of its own, with its own fields. Variant names belong to the enum: `Shape.Circle`. A `fun` in the enum body works on any of its variants.

```destrier
enum Shape {
    Circle { radius: Float }
    Rectangle { width: Float, height: Float }
    Empty

    fun area() -> Float {
        match self {
            Shape.Circle { radius } => 3.14159 * radius * radius
            Shape.Rectangle { width, height } => width * height
            Shape.Empty => 0.0
        }
    }
}

shapes = [Shape.Circle(radius = 1.0), Shape.Rectangle(2.0, 3.0), Shape.Empty]
for shape in shapes {
    print(shape.area())
}
```

```text output
3.14159
6.0
0.0
```

A `match` on a `Shape` must cover every variant; leaving one out is a compile error that names it.

`==` compares two values of an enum: they are equal when they are the same variant with equal fields. `Shape.Empty == Shape.Empty` is `true`, and `Shape.Circle(radius = 1.0) == Shape.Circle(radius = 2.0)` is `false`. This needs every field of every variant to compare with `==` itself; an enum with an `equals` method of its own uses that instead.

An enum whose variants all hold nothing can list them, in the order they are declared:

```destrier
enum Mood {
    Calm
    Upbeat
    Driving
}

print(Mood.variants().length())
print(Mood.Upbeat.name())
print(Mood.named("driving") == Mood.Driving)
print(Mood.named("sleepy") is none)
```

```text output
3
upbeat
true
true
```

`name()` is the variant's name in small letters, with a dash between words (`VeryDark` is `very-dark`), as the options of a [command](library/cli.md) write it, and `Mood.named(text)` finds the variant again: `none` when there is no such one. It takes capitals, and leaves dashes and underscores aside. An enum with a `name() -> String` of its own keeps it, and `named` then looks for exactly what it gives.

Enums are JSON (see the [json module](library/json.md)) and database columns (see [sql](library/sql.md)): a variant is written as its name, `"Open"`, when no variant of the enum has fields, and otherwise as an object naming it under `"type"`, `{"type": "Circle", "radius": 1.0}`.

## Match

`match` compares a value with patterns, top to bottom, and runs the first arm that fits. It is an expression, and the compiler rejects it unless every possible value is covered.

```destrier
fun describe(number: Int) -> String {
    match number {
        0 => "zero"
        1..=9 => "small"
        n if n < 0 => "negative"
        _ => "large"
    }
}

class User {
    name: String
    age: Int
}

fun label(user: User) -> String {
    match user {
        User { name, age } if age >= 18 => "{name} is an adult"
        User { name, .. } => "{name} is a minor"
    }
}

print(describe(7))
print(describe(-3))
print(describe(1000))
print(label(User("Ada", 36)))
print(label(User("Bo", 9)))
```

```text output
small
negative
large
Ada is an adult
Bo is a minor
```

Patterns are literals (`0`, `"yes"`, `true`), ranges of whole numbers (`1..=9`), names that bind the value (`n`), the wildcard `_`, classes with their fields (`User { name, .. }`, where `..` ignores the other fields), enum variants, `none`, and `Failure(...)` (next sections). `"a" | "b"` matches either of several patterns, which can't bind names; any pattern can hold one (`Token.Word { text = "if" | "else" }`). `pattern if condition` adds a guard. `value is Pattern` tests one pattern and gives a `Bool`.

### Lists

A list is matched by its items: `[]` is the empty list, `[only]` a list of one item, `[first, second]` one of two. `..` stands for any number of items, and `..rest` binds them to a list. Each item is a pattern of its own.

```destrier
fun sum(numbers: List<Int>) -> Int {
    match numbers {
        [] => 0
        [first, ..rest] => first + sum(rest)
    }
}

fun run(command: String) -> String {
    match command.split(" ") {
        ["go", place] => "going to {place}"
        ["say", ..words] => words.join(" ")
        [first, .., last] => "from {first} to {last}?"
        _ => "what?"
    }
}

print(sum([1, 2, 3]))
print(run("go home"))
print(run("say good morning"))
print(run("one two three"))
print(run("hm"))
```

```text output
6
going to home
good morning
from one to three?
what?
```

The compiler counts the lengths the arms cover: `[]` and `[first, ..rest]` together cover every list, so `sum` needs no `_`.

### Taking a value apart

The same patterns take a value apart outside `match`, on the left of `=`:

```destrier
class Point {
    x: Int
    y: Int
}

class Line {
    start: Point
    end: Point
    name: String
}

Point { x, y } = Point(3, 4)
print(x + y)

line = Line(Point(1, 1), Point(9, 1), "base")
Line { start: Point { x: left, .. }, end: Point { x: right, .. }, .. } = line
print(right - left)
```

```text output
7
8
```

Only a pattern that matches every value can stand there: `[first, ..rest] = numbers` is an error, since `numbers` may be empty. Use `match`, which says what happens then.

## Missing values: `T?`

There is no null. A value that may be missing has the type `T?`: it is either a `T` or `none`. Nothing wraps the value, so a present value is just the value. An `if` without an `else` gives a `T?`.

```destrier
class User {
    name: String

    fun to_string() -> String { "User {self.name}" }
}

fun find_user(id: Int) -> User? {
    if id == 1 { User("Max") }
}

user = find_user(1)
user? {
    print("found {user.name}")
} else {
    print("nobody")
}

missing = find_user(2)
print(missing ?? User("Guest"))
print(missing ? missing.name : "no name")
print(missing is none)

fun first_letter(id: Int) -> String? {
    user = find_user(id)?
    user.name.slice(0, 1)
}

print(first_letter(1) ?? "-")
print(first_letter(2) ?? "-")
```

```text output
found Max
User Guest
no name
true
M
-
```

The tools for an optional value:

| Write | Meaning |
| --- | --- |
| `value? { ... } else { ... }` | Run the block when the value is there; inside it the name has the plain type |
| `value ?? fallback` | The value, or the fallback when it is missing |
| `value ? a : b` | `a` when the value is there (it is narrowed inside `a`), else `b` |
| `value?` | In a function returning `U?`, return `none` at once when the value is missing |
| `value is none` | `true` when it is missing |

`?` always asks "is it there?", never "is it true?" and never "did it succeed?": failures have their own operator, `!` (next section). A `Bool` is chosen on with `if`.

`==` and `!=` compare an optional with a value of its type, or with another optional: a missing value equals only another missing one.

```destrier
owner: Int? = 3
nobody: Int? = none
print(owner == 3)
print(nobody == 3)
print(["serve"].first() == "serve")
```

```text output
true
false
true
```

The compiler narrows names: after `if user is none { return ... }`, `user` is a plain `User` for the rest of the block. The `else` branch of `if user is none` narrows it the same way, and tests combine: after `if first is none || second is none { return ... }`, and in its `else`, both are there; in the body of `if !(first is none) && !(second is none)`, too. The right side of `||` knows the left side was false, and that of `&&` knows it was true: `name is none || name.length() == 0` reads `name` as a `String` after `||`. A `match` arm's body knows its guard was true. Paths of fields narrow the same way, since nothing can change between two reads:

```destrier
class Item {
    name: String
    supplier: String?
}

fun line(item: Item) -> String {
    supplier = item.supplier ? " from {item.supplier}" : ""
    "{item.name}{supplier}"
}

print(line(Item("cheese", "Ferme Duval")))
print(line(Item("bread", none)))
```

```text output
cheese from Ferme Duval
bread
```

## Failures: `T ! E`

A function that can fail returns `T ! E`: a `T`, or a failure carrying an error of type `E`. It returns plain values when it succeeds and leaves with `fail error` when it does not. There are no exceptions, and nothing wraps the value.

```destrier
fun parse_age(text: String) -> Int ! String {
    age = text.to_int() ?? fail "not a number: {text}"
    if age < 0 {
        fail "negative age: {age}"
    }
    age
}

fun total_age(first: String, second: String) -> Int ! String {
    a = parse_age(first)!                 // on failure, total_age fails too
    b = parse_age(second)!
    a + b
}

print(match total_age("30", "12") {
    Failure(_) => 0
    succeeded => succeeded
})
print(match total_age("30", "twelve") {
    Failure(_) => 0
    succeeded => succeeded
})

match parse_age("-5") {
    Failure(message) => print("failed: {message}")
    age => print("age {age}")
}
```

```text output
42
0
failed: negative age: -5
```

A failure has the same tools as a missing value, spelled with `!` where a missing value uses `?`:

| Write | Meaning |
| --- | --- |
| `value!` | In a function that can fail, fail at once with the same error (`value?` is only for `T?`) |
| `value! { ... } else { ... }` | Run the block when the value succeeded; inside it the name has the plain type |
| `value ! a : b` | `a` when the value succeeded (narrowed inside `a`), else `b` |
| `match` with a `Failure(error)` arm | Read the error |

The two kinds never mix: `?` on a value that can fail, or `!` on a `T?`, is a compile error that names the right operator, and `dst fix` rewrites it. There is no fallback operator for failures: `??` only replaces `none`, because a fallback would hide which failure happened. A list item that may be missing is read with `items.get(index) ?? fallback` instead of `items[index]`. `value!` after a value never means "surely there" as in Kotlin or TypeScript: it always passes a failure up.

Ignoring a value that may have failed is a compile error, so a failure can never be dropped by accident:

```destrier error
fun parse_age(text: String) -> Int ! String {
    text.to_int() ?? fail "not a number: {text}"
}

parse_age("30")
```

```text output
error: this can fail, but the failure is ignored
 --> example.dst:5:1
  |
5 | parse_age("30")
  | ^^^^^^^^^^^^^^^ this is `Int ! String`
  = help: pass it up with `!`, or handle it with `match` or `value! { } else { }`

1 error found in example.dst
```

The error can be any type. A class makes errors that carry details and can be matched on:

```destrier
class TooLarge {
    limit: Int
    actual: Int

    fun to_string() -> String { "{self.actual} is over the limit of {self.limit}" }
}

fun check(size: Int) -> Int ! TooLarge {
    if size > 100 { fail TooLarge(limit = 100, actual = size) }
    size
}

match check(250) {
    Failure(error) => print("too large by {error.actual - error.limit}")
    size => print("fine: {size}")
}
```

```text output
too large by 150
```

The top level of a script may pass failures up too. The program then stops, prints `error:` and the error's `to_string()` on standard error, and exits with code 1:

```destrier fails
fun parse_age(text: String) -> Int ! String {
    text.to_int() ?? fail "not a number: {text}"
}

print("before")
age = parse_age("abc")!
print("age {age}")
```

```text output
error: not a number: abc
```

A few built-in operations can fail too. `items[5]` is a `T ! IndexError`, `map[key]` a `V ! KeyError`, `a / b` and `a % b` on `Int`s a `Int ! DivisionByZero` (unless the divisor can be seen not to be zero: a literal, as in `n / 2`, what works out to one, as in `n / (2 * steps())` with `fun steps() -> Int { 4 }`, or one kept away from zero, as in `n / count.maximum(1)`), and `base.power(n)` an `Int ! NegativeExponent` (unless `n` is a literal, as in `base.power(2)`).

```destrier
items = [10, 20, 30]
print(items[1]!)
print(items.get(5) ?? -1)
print(items.get(5) ?? -1)

fun average(numbers: List<Int>) -> Int ! DivisionByZero {
    (numbers.sum() / numbers.length())!
}

print(match average([1, 2, 6]) {
    Failure(_) => 0
    succeeded => succeeded
})
empty: List<Int> = []
print(match average(empty) {
    Failure(error) => error.to_string()
    value => value.to_string()
})
```

```text output
20
-1
-1
3
division by zero
```

A function fails with one error type, so a failure of another type has to be changed before `!` passes it up. `.map_failure(change)` changes it with a function, and `!` changes it by itself when the function's error class has a static `from` taking the failure:

```destrier
class DiskError {
    message: String
}

class Unavailable {
    message: String

    fun from(error: DiskError) -> Unavailable {
        Unavailable("the disk failed: {error.message}")
    }
}

fun read_size(name: String) -> Int ! DiskError {
    if name == "" { fail DiskError("no name") }
    name.length()
}

fun size(name: String) -> Int ! Unavailable {
    read_size(name)!                      // through Unavailable.from
}

fun size_or_text(name: String) -> Int ! String {
    fun text(error: DiskError) -> String {
        "could not read {name}: {error.message}"
    }
    read_size(name).map_failure(text)!
}

print(match size("") {
    Failure(error) => error.message
    value => "{value}"
})
print(match size_or_text("") {
    Failure(message) => message
    value => "{value}"
})
```

```text output
the disk failed: no name
could not read : no name
```

Real bugs stop the program with a panic instead: `panic("message")`, recursion deeper than the stack, running out of memory. A panic prints `panic:` and the message and exits with code 101. It cannot be caught.

For many values that may fail, the first failure wins in two ways. A `for` expression consumed at once with `.to_list()` may use `!`, which leaves the function as it would in a `for` statement, and `all_or_failure()` turns a `List<T ! E>` into a `List<T> ! E`:

```destrier
fun parse_all(texts: List<String>) -> List<Int> ! String {
    (for text in texts {
        text.to_int() ?? fail "not a number: {text}"
    }).to_list()
}

fun parse_one(text: String) -> Int ! String {
    text.to_int() ?? fail "not a number: {text}"
}

print(parse_all(["1", "2"])!.sum())
print(match ["3", "x", "y"].map(parse_one).all_or_failure() {
    Failure(message) => message
    numbers => "{numbers.sum()}"
})
```

```text output
3
not a number: x
```

### Both at once: `T? ! E`

A value can be both: a lookup that may fail, and may find nothing, is a `T? ! E`. `?` and `!` stay separate there too, and doing both is always written out with `!?`: `value!?` passes the failure up and then `none`, `value!? { }` runs when it succeeded with a value, and `value !? a : b` chooses on both.

```destrier
fun find(id: Int) -> String? {
    if id == 1 { "Max" }
}

fun load(id: Int) -> String? ! String {
    if id < 0 { fail "negative id {id}" }
    find(id)
}

fun shout(id: Int) -> String? ! String {
    name = load(id)!?           // fails, or gives none, like load
    name.uppercase()
}

fun describe(id: Int) -> String {
    loaded = load(id)
    loaded!? { "found {loaded}" } else { loaded ! "nobody" : "failed" }
}

print(describe(1))
print(describe(2))
print(describe(-1))
print(load(1) !? "yes" : "no")
shouted = shout(1)
print(shouted !? shouted : "-")
```

```text output
found Max
nobody
failed
yes
MAX
```

## Automatic concurrency

There is no `async`, `await`, thread or future in Destrier. The compiler builds a dependency graph of each block, and a thread pool runs every statement as soon as the values it reads exist. In this program the two `fibonacci` calls run on two cores at once, and the first `print` does not wait for either:

```destrier
fun fibonacci(n: Int) -> Int {
    if n < 2 { n } else { fibonacci(n - 1) + fibonacci(n - 2) }
}

a = fibonacci(30)          // starts at once
b = fibonacci(31)          // runs at the same time as a
print("computing...")      // does not wait for a or b
print("sum: {a + b}")      // waits for both
```

```text output
computing...
sum: 2178309
```

This is safe because nothing is ever mutated: two statements cannot race on the same value. What still needs an order is effects, the things a program does to the outside world. Every effect acts on a target:

- `print` and `read_line` act on the console;
- file functions act on one file (a folder counts as the files inside it);
- web requests act on one URL;
- `now()` acts on the clock, and waits for every statement above it in its block, so that timing some work just works.

Effects on the same target happen in the order they are written, so the console output and each file's contents are exactly what a one-thread run gives. Effects on different targets may happen at the same time. The compiler infers all of this; a function is effectful simply because it does something effectful.

```destrier
from files import write_file, read_file

fun fibonacci(n: Int) -> Int {
    if n < 2 { n } else { fibonacci(n - 1) + fibonacci(n - 2) }
}

a = fibonacci(25)
b = fibonacci(26)
write_file("a.txt", "{a}")!          // waits for a only
write_file("b.txt", "{b}")!          // waits for b only, alongside a.txt
print("a.txt holds {read_file("a.txt")!}")   // waits for the write of a.txt
print("b.txt holds {read_file("b.txt")!}")   // and the print before it
```

```text output
a.txt holds 75025
b.txt holds 121393
```

`dst graph file.dst` prints what each statement waits for and why. For the program above:

```text
fun fibonacci
  effects: none
  4: if n < 2 { n } else { fibonacci(n - 1) + fibonacci(n - 2) }

top level
  effects: console, file "a.txt" (read), file "a.txt", file "b.txt" (read), file "b.txt"
  7: a = fibonacci(25)
  8: b = fibonacci(26)
  9: write_file("a.txt", "{a}")?
     effects: file "a.txt"
     after: 7 (a)
     may leave early
  10: write_file("b.txt", "{b}")?
      effects: file "b.txt"
      after: 8 (b)
      may leave early
  11: print("a.txt holds {read_file("a.txt")?}")
      effects: console, file "a.txt" (read)
      after: 9 (file "a.txt" (read))
      may leave early
  12: print("b.txt holds {read_file("b.txt")?}")
      effects: console, file "b.txt" (read)
      after: 10 (file "b.txt" (read)), 11 (console)
      may leave early
```

Some details worth knowing:

- When a statement leaves early (a `!` that fails, a `?` on `none`, `return`, `fail`), the effects written before it still happen, and those written after it that have not started are cancelled. Effects on other targets written after a `!` or `?` may already have run; effects written after a `return` or `fail` (a guard clause such as `if done { return () }`) always wait for it, so they never run once the function has left there.
- Loops use the pool too: `map` and `filter` with a function that has no effects compute many items at once, and the output is still that of a one-thread run.
- The items of `map` and of a `for` statement over a list also run together when they have effects on different targets. `urls.map(fetch)` sends every request at once when the URLs differ, and `for path in paths { append_file(path, "!") ?? () }` changes different files at the same time, while two items that name the same file keep their order. A body that prints runs its items one after the other, since every item shares the console.
- `DESTRIER_THREADS=1` runs a program on one thread; by default there is one thread per core the program may use (on Linux, its CPU affinity and its container's CPU limit count, not only the machine's cores). `DESTRIER_STATS=1` prints how much ran in parallel.

## Atomic blocks

Effects on different targets are independent, so a failure halfway through can leave some done and others not. When several effects must happen together or not at all, put them in an `atomic` block. File changes inside it are staged, printed text is held back, and everything takes effect only when the whole block succeeds.

```destrier
from files import write_file, read_file, file_exists

fun save_pair(first: String, second: String, fail_halfway: Bool) -> Unit ! String {
    atomic {
        match write_file("one.txt", first) {
            Failure(_) => fail "cannot write one.txt"
            succeeded => succeeded
        }
        if fail_halfway {
            fail "stopped halfway"
        }
        match write_file("two.txt", second) {
            Failure(_) => fail "cannot write two.txt"
            succeeded => succeeded
        }
        print("saved both")
    }
}

match save_pair("1", "2", true) {
    Failure(_) => print("first try failed")
    succeeded => succeeded
}
print(file_exists("one.txt"))
save_pair("1", "2", false)!
print(read_file("one.txt")! + read_file("two.txt")!)
```

```text output
first try failed
false
saved both
12
```

The first call wrote `one.txt` inside the block, but the block failed, so the write never happened. A block is cancelled when a `!`, `?` or `fail` inside it leaves the function, when the block's value is a failure, or when the program stops. Reads inside a block see its own writes. Web requests are the exception: a server has already seen a request, so a failed block cannot take it back. Email is held instead: a message is delivered only when the block succeeds (see [Mail](library/mail.md#in-atomic-blocks-and-server-handlers)).

## Resources: `with`

Some values hold something that must be given back when the program is done with them: a connection, a lock, a temporary folder. A `with` block binds such a value for the block and calls its `close()` method once the block is done.

```destrier
class Connection {
    name: String

    fun query(text: String) -> String {
        "{self.name} answered {text}"
    }

    fun close() -> Unit {
        print("closed {self.name}")
    }
}

fun connect(name: String) -> Connection ! String {
    if name == "" {
        fail "no server name"
    }
    print("opened {name}")
    Connection(name)
}

fun ask(server: String) -> String ! String {
    with connection = connect(server)! {
        connection.query("ping")
    }
}

print(ask("primary")!)
match ask("") {
    Failure(message) => print("failed: {message}")
    answer => print(answer)
}
```

```text output
opened primary
closed primary
primary answered ping
failed: no server name
```

Any value with a `close()` method can be used, as with every shape in Destrier; there is no interface to declare. The block's value is the value of `with`, so `ask` gives the answer, and the connection is already closed when it is printed.

- **Close waits for the block, nothing else does.** The lines of the block still run as soon as their inputs exist, in parallel when they can. Only `close()` waits, until every line of the block is done.
- **Early exits close too.** When a `!`, `?`, `return` or `fail` leaves the function from inside the block, the resources are closed first, then the function leaves.
- **So do a panic, `exit` and Ctrl-C.** What the block opened is closed before the program ends, the last opened first. A program stopped with Ctrl-C, `kill` (SIGTERM) or by its terminal closing still ends as stopped by that signal, once everything is closed; a second Ctrl-C ends it at once. In a server, a request that panics closes what it opened.
- **A resource that fails to open never enters the block.** Open it with `!` (or `?`): `with connection = connect(server)!`. A value that may be absent or a failure is refused, so the block never sees a half-open resource.
- **Several resources** are written `with a = open_a()!, b = open_b(a)! { ... }`. They open left to right and close in the reverse order. When `b` fails to open, `a` is still closed.
- **When closing can fail**, `close()` returns `Unit ! E` and the `with` gives `T ! E`: pass it up with `!` (`with c = connect()! { ... }!`) or match it. When the block itself fails, its failure is the one you get. (On an early exit the exit wins, and a failure of `close()` is dropped.)
- **A resource stays in its block.** The block's value, a `return` or a `fail` that could carry the resource out (directly, in a list, or in a field of an object) is a compile error: give back what you read from it instead.

In an `atomic` block, closing is one more effect of the block.

The standard library has three resources made for `with`: a [temporary folder](library/files-and-paths.md#temporary-folders) deleted at the end, an [HTTP client](library/http.md#client-one-connection-for-many-requests) keeping its connections open between requests, and a [mail session](library/mail.md#sessions-many-messages-over-one-connection) sending many messages over one connection.

## Annotations

An annotation wraps a function in another one. `@logged` above `fun add` means that `add` is what `logged(add)` gives: `logged` takes the function and gives one to use in its place. An annotation with arguments, `@retry(3)`, passes them after the function: `retry(add, 3)`.

So that one wrapper fits functions of any parameters, it takes them as an argument pack: `Arguments` stands for the whole list of parameter types, `(...Arguments) -> R` for a function taking them, `...arguments: Arguments` for a parameter taking them all, and `handler(...arguments)` passes them on. The annotated function keeps its own signature, defaults and names included.

```destrier
fun logged<Arguments, R>(handler: (...Arguments) -> R) -> (...Arguments) -> R {
    fun wrapped(...arguments: Arguments) -> R {
        print("calling")
        handler(...arguments)
    }
    wrapped
}

@logged
fun add(a: Int, b: Int = 10) -> Int {
    a + b
}

print(add(1, 2))
print(add(5))
```

```text output
calling
3
calling
15
```

Annotations apply from the bottom up: `@logged` above `@retry(3)` logs each call of the retrying function. A function with an argument pack can only be used as an annotation. The `server` module's routes are annotations too: `@app.get("/users/{id}")` (see [web servers](library/server.md)).

## Modules

A program can span several files. `from a.b import x, y` reads the file `a/b.dst` and brings in the names `x` and `y`. Module paths start from the folder of the script given to `dst`. A leading dot looks next to the importing file instead, and each extra dot goes one folder up. Everything at the top level of a file can be imported unless it is marked `private`.

```destrier file=geometry/shapes.dst
from .numbers import double

class Circle {
    radius: Float
}

fun area(circle: Circle) -> Float {
    double(half_area(circle.radius))
}

private fun half_area(radius: Float) -> Float {
    1.5 * radius * radius
}
```

```destrier file=geometry/numbers.dst
fun double(value: Float) -> Float {
    value * 2.0
}
```

With those two files in a `geometry` folder, the main script:

```destrier
from geometry.shapes import Circle, area

print(area(Circle(radius = 2.0)))
```

```text output
12.0
```

`as` imports a name under another one, for two modules that declare the same name: `from i18n import fill as fill_text`.

A file passes on what it imports: with `from .shapes import Circle` in `geometry/index.dst`, other files can write `from geometry.index import Circle`, so a folder can offer one front file. An import written `private from .shapes import area` is for the file's own use and is not passed on.

Only the entry script has statements that run; imported files only declare functions, classes, enums and types. Files may import each other in a cycle. The standard library's modules are imported the same way, by plain name: `from json import parse`. A file of your project with the same name as a library module (`json.dst`) makes that import an error until one of them is renamed. Code shared between projects comes in [packages](tools/packages.md): `dst add github.com/someone/markdown`, then `from markdown import render`.

## Tests

A test is a function marked `@test`, in any file. `expect(condition)` checks something and, when it is false, reports it and lets the test go on; a comparison shows both sides. `dst test` runs every test of the project, each in its own process with fresh databases (see [Testing](tools/testing.md)).

```destrier check
fun double(value: Int) -> Int {
    value * 2
}

@test
fun doubles() {
    expect(double(2) == 4)
    expect(double(-3) == -6)
}
```

## Where to go next

- The [standard library reference](library/README.md) describes every built-in method and every library module.
- [Web servers](library/server.md) builds an HTTP API from annotated functions.
- [Generics](language/generics.md), [default values](language/defaults.md) and [effects and concurrency in depth](language/effects.md) go further than this tour.
- The [design rationale](rationale/README.md) explains why Destrier works this way, and [spec-questions.md](spec-questions.md) records every design decision in detail.
- The programs under [tests/cases/run](../tests/cases/run) are small examples with their expected output.
