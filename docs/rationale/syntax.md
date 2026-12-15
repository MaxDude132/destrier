# Syntax

The syntax aims to be familiar to someone who knows Kotlin, Swift, Rust or Python, and to read like plain English.

## Braces, no semicolons

Blocks use braces and statements end at a new line, in the spirit of Kotlin (decided 2026-12-11). Significant indentation was not chosen: braces make expression blocks (`if`, `match` and blocks are expressions) unambiguous. A line continues after an open bracket, a trailing operator, or when the next line starts with `.` or `else`.

## Full words

Names are full words: `square_root`, not `sqrt`; `minimum`, not `min`. The accepted exceptions are `fun`, `Int` and `Bool`, which every reader knows, and single-letter type parameters such as `T` (decided 2026-12-11 and 12). Library methods follow Kotlin's names where it has one (`sorted`, `reversed`, `first`), without its abbreviations.

## `?` asks one question

`?` always means "is a value there?", never "is it true?" (decided 2026-12-11). `value?` passes absence up, `value ?? fallback` gives a fallback, `value ? a : b` chooses on presence, and `value? { }` runs a block when it is there.

## `!` is for failure

Since 2026-12-15, failures have their own operator, matching their type `T ! E`: `value!` passes a failure up, `value! { }` runs a block on success, and `value ! a : b` chooses on success. Before, `?` did both jobs, so `parse(text)?` and `find(id)?` looked the same although one could fail and the other only be absent. Doing both on a `T? ! E` is written out: `value!?`, `value!? { }`, `value !? a : b` (Maxime: "keep them separate for real, and make it explicit when we want both behaviours at once"). Using one on the other kind is a compile error with a fix that `dst fix` and the editor apply.

`value!` looks like Kotlin's, Swift's or TypeScript's "surely not null" operator, and means something else: it never claims a value is there, it passes the failure to the caller. The error messages say so when `!` is used on a `T?`. `!=` and `!ready` keep their meaning: a postfix `!` touches the value before it, a choice's `!` has spaces around it, and `!` before a value is "not". Choosing on a `Bool` is always `if`. `??` binds tighter than comparisons, so `age ?? 0 > 18` means `(age ?? 0) > 18`.

## No anonymous functions, for now

Many forms were shown and set aside (decided 2026-12-12, "for now"): arrow lambdas `(n) => n * 2`, anonymous `fun(n: Int) { ... }`, Kotlin's `{ n -> ... }`, Swift's trailing block `map { number in ... }`, an `it` placeholder and `_` gaps in a call. Instead, a `fun` may be declared inside a function body, passed by name, and it reads the bindings around it (a closure):

```destrier
fun scale(numbers: List<Int>, factor: Int) -> List<Int> {
    fun times_factor(number: Int) -> Int { number * factor }
    numbers.map(times_factor)
}

print(scale([1, 2, 3], 10))
```

```text output
[10, 20, 30]
```

A named local function documents what it does, has typed parameters like every other function, and keeps long chains readable. A shorter form may be added later if it proves needed. There is no pipe operator for the same reason.

## Pairs and maps

`a -> b` is a general pair, usable anywhere, and maps are built from pairs: `Map("Ada" -> 36, "Max" -> 12)`, sets the same way, `Set(1, 2)` (decided 2026-12-12). Rejected for pairs: Kotlin's `a to b`, `a => b`, tuples `(a, b)` and `a: b`. Rejected for maps: a Swift-style literal `["a": 1]` and a brace literal `{"a": 1}`, which would clash with blocks and with shapes. Building a map by calling its constructor needs no new syntax at all. (It was first written `Map.of(...)`; the `of` was dropped the same day.)

## Strings

`"{expression}"` puts any expression in a string (decided 2026-12-11). A plain string may span lines, holding its line breaks and indentation as written (decided 2026-12-14, reversing the first rule that strings could not span lines); triple-quoted strings and joining adjacent literals were rejected, since one kind of string is enough.

## Imports

`from geometry.shapes import Circle, area`, like Python's from-import, is the only form (decided 2026-12-12). Whole-module imports (`import geometry.shapes`, then `shapes.area`) were rejected, so a name in a file always means one thing that is visible at the top. Everything at the top level can be imported unless marked `private`; an `export` keyword and "everything public" were rejected. Paths start from the entry script's folder, and a leading dot is relative to the importing file. The standard library is imported the same way, with no `std.` prefix: `from json import parse`. A project file with the same name as a library module makes that import an error, rather than silently preferring one or the other.

## Default values

Parameters and fields take defaults Kotlin style, after the type: `port: Int = 80` (decided 2026-12-14). Rejected: constants only, and defaulted parameters anywhere in the list. A default can be any expression and use the parameters before it.

## Annotations and argument packs

`@app.get("/users/{id}")` above a function, as in Python and FastAPI (decided 2026-12-14). A wrapper that fits functions of any parameters takes them as an argument pack: `fun logged<Arguments, R>(handler: (...Arguments) -> R) -> (...Arguments) -> R`. Exact signatures only, and an opaque `Call` value, were rejected: the pack keeps the wrapped function's parameters typed.
