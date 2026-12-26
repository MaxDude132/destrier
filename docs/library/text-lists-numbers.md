# Text, lists and numbers

These methods are built into the compiler and need no import. Nothing changes in place: every method returns a new value. Positions and lengths count characters (Unicode code points), not bytes.

The global functions are here too:

| Function | Type | Notes |
| --- | --- | --- |
| `print(value)` | `Unit` | Writes `value.to_string()` and a line break to the console |
| `read_line()` | `String?` | One line from standard input, without its line break; `none` at the end of input |
| `panic(message)` | never returns | Stops the program: prints `panic: message`, exit code 101 |

`print` and `read_line` act on the console, so they keep their order. File functions moved to the [`files` module](files-and-paths.md).

## `String`

| Method | Gives | Notes |
| --- | --- | --- |
| `length()` | `Int` | Characters, not bytes |
| `is_empty()` | `Bool` | |
| `to_int()`, `to_int(base)` | `Int?` | An optional sign and digits only, no spaces. With a base from 2 to 36, the digits of that base, letters in either case: `"ff".to_int(16)` is 255 |
| `to_float()` | `Float?` | What C's `strtod` reads, without leading spaces |
| `to_string()` | `String` | The text itself |
| `contains(part)` | `Bool` | Matches the case of letters |
| `icontains(part)` | `Bool` | Ignores the case of letters `lowercase` changes (accented Latin, Greek, Cyrillic): `"École".icontains("éco")` |
| `starts_with(prefix)` | `Bool` | |
| `ends_with(suffix)` | `Bool` | |
| `istarts_with(prefix)`, `iends_with(suffix)` | `Bool` | Like `starts_with` and `ends_with`, ignoring the case of letters as `icontains` does |
| `index_of(part)` | `Int?` | Position of the first match |
| `split(separator)` | `List<String>` | `split("")` gives the characters |
| `lines()` | `List<String>` | Splits at `\n`, drops a `\r` before it; a final line break adds no empty line |
| `words()` | `List<String>` | Splits at runs of white space; no empty pieces |
| `characters()` | `List<String>` | One string per character |
| `trim()`, `trim_start()`, `trim_end()` | `String` | Removes ASCII white space |
| `uppercase()`, `lowercase()` | `String` | Latin (with accents), Greek and Cyrillic letters, one to one |
| `replace(old, new)` | `String` | Every occurrence |
| `repeat(times)` | `String` | |
| `pad_start(width, fill = " ")`, `pad_end(width, fill = " ")` | `String` | Adds characters of `fill`, repeated and cut as needed, before or after the text until it is `width` characters long |
| `slice(start, end)` | `String` | From `start` up to, not including, `end`; bounds are clamped |

Strings are joined with `+` or interpolation: `"{name} is {age}"`. `<`, `>` and the other comparisons order strings character by character. Escapes are `\n`, `\r`, `\t`, `\"`, `\\` and `\{`; a raw string, `r"..."` or `r#"..."#`, has none and no interpolation. Patterns are in the [`regex` module](regex.md).

```destrier
line = "  Hello, Wörld!  "
text = line.trim()
print(text.length())
print(text.uppercase())
print(text.contains("Wörld"))
print(text.index_of("W") ?? -1)
print(text.slice(7, 99))                 // clamped to the end
print("a,b,,c".split(",").join(" | "))
print("first\nsecond\n".lines().length())
print("banana".replace("an", "AN"))
print("ab".repeat(3))
print("42".to_int() ?? 0)
print("forty".to_int() ?? 0)
print("2.5".to_float() ?? 0.0)
print("Ada" < "Bo")
print("  the  quick\tfox ".words().join("|"))
print("[{"7".pad_start(3, "0")}] [{"ab".pad_end(4)}]")
```

```text output
13
HELLO, WÖRLD!
true
7
Wörld!
a | b |  | c
2
bANANa
ababab
42
0
2.5
true
the|quick|fox
[007] [ab  ]
```

## `Bytes`

Data that is not text: a picture, a zip, a hash. Like `String`, a `Bytes` value never changes, but its positions and lengths count bytes, and each byte is an `Int` from 0 to 255. Files ([`read_bytes`](files-and-paths.md)), HTTP bodies and bucket files give bytes; text becomes bytes with `text.to_bytes()`, which copies nothing.

| Method | Gives | Notes |
| --- | --- | --- |
| `length()` | `Int` | Bytes |
| `is_empty()` | `Bool` | |
| `get(index)` | `Int?` | The byte at `index`, 0 to 255; `none` past the end |
| `slice(start, end)` | `Bytes` | From `start` up to, not including, `end`; bounds are clamped |
| `contains(part)`, `starts_with(prefix)`, `ends_with(suffix)` | `Bool` | `part` is `Bytes` |
| `index_of(part)` | `Int?` | Byte position of the first match |
| `to_text()` | `String ! TextError` | The bytes as text; fails with a `TextError` whose `position` is the first byte that starts no UTF-8 character |
| `to_list()` | `List<Int>` | One `Int` per byte |
| `to_int()`, `to_int_little()` | `Int` | The number the bytes write, the most significant byte first, or last (`little`); never negative, 0 for no bytes |
| `to_hex()` | `String` | Two lowercase hexadecimal digits per byte |
| `to_base64()`, `to_base64url()` | `String` | Base64, padded; or the URL-safe alphabet, unpadded |
| `to_base32()` | `String` | Base32 (RFC 4648), padded |
| `to_bytes()` | `Bytes` | The bytes themselves: `Bytes` fits wherever text or bytes are taken |

`Bytes.from_hex(text)`, `Bytes.from_base64(text)` (either alphabet, padded or not, line breaks skipped), `Bytes.from_base32(text)` (either case, padded or not, spaces and dashes skipped) and `Bytes.from_list(items)` make bytes, or give `none` when the text or the list holds no bytes. Bytes join with `+` and compare with `==`.

A binary file is built from pieces:

| Function | Gives | Notes |
| --- | --- | --- |
| `Bytes.of(77, 84, 104, 100)` | `Bytes` | The bytes written, any count of them. `Bytes?` when one is not a number written from 0 to 255 (a name, a sum), since it may not be a byte |
| `Bytes.from_int(value, size)` | `Bytes?` | The number on `size` bytes, the most significant first (big-endian); `none` when it is negative or needs more bytes |
| `Bytes.from_int_little(value, size)` | `Bytes?` | The same, the least significant byte first |
| `Bytes.join(pieces)` | `Bytes` | The pieces of a `List<Bytes>` one after another, copied once, where joining them with `+` in a `fold` copies the start again at every step |

```destrier
fun number(value: Int, size: Int) -> Bytes ! String {
    Bytes.from_int(value, size) ?? fail "{value} does not fit in {size} bytes"
}

header = Bytes.join(["MThd".to_bytes(), number(6, 4)!, number(1, 2)!, number(480, 2)!])
print(header.to_hex())
print(header.slice(10, 12).to_int())
print(Bytes.of(0xe0, 0x01).to_int_little())
print(Bytes.from_int(70000, 2) is none)
```

```text output
4d54686400000006000101e0
480
480
true
```

They have no `to_string`: show them with `to_hex()`, or read them as text with `to_text()`, so that a body is never printed as text by accident.

```destrier
data = "héllo".to_bytes()
print(data.length())
print(data.to_hex())
print(data.get(1) ?? -1)
print(data.slice(0, 3).to_hex())
print(data.to_text()!)
match data.slice(0, 2).to_text() {
    Failure(error) => print("{error}, at {error.position}")
    text => print(text)
}
print(data.to_base64())
print((Bytes.from_base64("aMOpbGxv") ?? "".to_bytes()) == data)
print((Bytes.from_list([0, 255]) ?? "".to_bytes()).to_hex())
print(Bytes.from_hex("not hex") is none)
```

```text output
6
68c3a96c6c6f
195
68c3a9
héllo
not UTF-8 text at byte 1, at 1
aMOpbGxv
true
00ff
true
```

## `List<T>`

Lists are written `[1, 2, 3]`. An empty list needs its type written somewhere: `empty: List<Int> = []`, unless the items next to it give it: `[[1, 2], []]` is a `List<List<Int>>`.

A list whose items can be printed prints the way it is written: `print([1, 2])` shows `[1, 2]`. Strings inside are quoted, with `\"`, `\\`, `\n`, `\t` and `\{` escaped, absent items show as `none`, and other items use their own `to_string`. So `["a", none].to_string()` is `["a", none]`.

| Method | Gives | Notes |
| --- | --- | --- |
| `list[index]` | `T ! IndexError` | Fails outside `0..length` |
| `to_string()` | `String` | Only when the items can be printed |
| `get(index)` | `T?` | `none` outside the list |
| `length()` | `Int` | |
| `is_empty()` | `Bool` | |
| `first()`, `last()` | `T?` | |
| `append(item)` | `List<T>` | |
| `append_all(items)` | `List<T>` | |
| `reversed()` | `List<T>` | |
| `slice(start, end)` | `List<T>` | Bounds are clamped |
| `take(count)`, `skip(count)` | `List<T>` | Clamped too |
| `map(transform)` | `List<U>` | `transform: (T) -> U` |
| `filter(keep)` | `List<T>` | `keep: (T) -> Bool` |
| `fold(initial, combine)` | `U` | `combine: (U, T) -> U`, from the first item to the last; `initial` may be `none` when `U` is optional |
| `find(test)` | `T?` | The first item passing `test` |
| `any(test)`, `all(test)` | `Bool` | Stop as soon as the answer is known |
| `count(test)` | `Int` | |
| `sorted_by(key)` | `List<T>` | `key: (T) -> K` with `K` an `Int`, `Float` or `String`, or [several of them](#sorting-by-several-keys) as a pair or a list; stable |
| `sorted_by_descending(key)` | `List<T>` | The same, largest key first; still stable |
| `minimum_by(key)`, `maximum_by(key)` | `T?` | The item with the smallest or the largest key, the first of equal ones; `none` for an empty list. Each key is worked out once, and nothing is sorted |
| `group_by(key)` | `Map<K, List<T>>` | The items that have the same key, together and in their order; `key: (T) -> K` with a `K` that can be [the key of a map](maps-sets-pairs.md#classes-as-keys). Like every map, it is ordered by key |
| `flat_map(transform)` | `List<U>` | `transform: (T) -> List<U>`; the lists it gives, joined |
| `with_index()` | `List<Pair<Int, T>>` | Each item with its position from 0 as `first` |
| `zip(other)` | `List<Pair<T, U>>` | The items at the same positions, in pairs: `names.zip(ages)`. `other` is a list or a generator; there are as many pairs as the shorter one has items |

Two lists are `==` when they have the same length and their items are `==` in order; this needs items `==` works on, as `contains` does.

Some methods only exist for some items:

| Method | Items | Gives |
| --- | --- | --- |
| `contains(item)`, `index_of(item)` | Anything `==` works on (basic types, classes with `equals`, enums, pairs, lists and maps of these) | `Bool`, `Int?` |
| `sorted()` | `Int`, `Float` or `String`, or a class with `equals` and `compare` ([classes as keys](maps-sets-pairs.md#classes-as-keys)), or pairs or lists of these | `List<T>`, stable |
| `minimum()`, `maximum()` | The same as `sorted()` | `T?`, the first of equal items |
| `sum()` | `Int` or `Float` | `T` (0 for an empty list) |
| `join(separator)` | `String` | `String` |
| `flatten()` | `List<U>` | `List<U>`: the items of every list |
| `to_set()` | Valid set items (see [maps and sets](maps-sets-pairs.md)), classes with `equals` and `compare` included | `Set<T>` |
| `to_map()` | `Pair<K, V>` | `Map<K, V>`, later pairs win |
| `present()` | `T?` | `List<T>`: the items that are there |
| `all_or_failure()` | `T ! E` | `List<T> ! E`: every item, or the first failure |

Methods taking a function take a named function or a local function; there are no anonymous lambdas. A method of a value is a function too: `parts.filter(form.contains)` keeps the parts that `form` holds.

```destrier
fun twice(number: Int) -> List<Int> { [number, number] }

kept = [1, 3]
print([1, 2, 3].filter(kept.contains))
print([1, 2].flat_map(twice))
print([[1], [2, 3]].flatten())
```

```text output
[1, 3]
[1, 1, 2, 2]
[1, 2, 3]
```

```destrier
class Person {
    name: String
    age: Int
}

fun age_of(person: Person) -> Int { person.age }
fun name_of(person: Person) -> String { person.name }
fun is_adult(person: Person) -> Bool { person.age >= 18 }
fun text(number: Int) -> String { "{number}" }
fun add(total: Int, number: Int) -> Int { total + number }

people = [Person("Ada", 36), Person("Bo", 9), Person("Cy", 18)]
print(people.sorted_by(age_of).map(name_of).join(", "))
print(people.filter(is_adult).length())
print(people.count(is_adult))
adult = people.find(is_adult)
print(adult ? adult.name : "nobody")
print(people.all(is_adult))

numbers = [5, 3, 8, 1, 9, 2]
print(numbers.sorted().map(text).join(" "))
print(numbers.reversed().take(2).map(text).join(" "))
print(numbers.slice(1, 3).map(text).join(" "))
print(numbers.sum())
print(numbers.fold(100, add))
print(numbers.maximum() ?? 0)
print(numbers.contains(8))
print(numbers[2]!)
print(numbers.get(10) ?? -1)
```

```text output
Bo, Cy, Ada
2
2
Ada
false
1 2 3 5 8 9
2 9
3 8
28
128
9
true
8
-1
```

The `adult = people.find(is_adult)
print(adult ? adult.name : "nobody")` line works because the top level of a script can use a `T?` value directly; inside a function returning `T?` it does the same.

### Generators

A range (`1..10`, `1..=10`) and a `for` used as a value are lazy `Generator<T>`s: nothing runs until they are consumed. Generators have `map`, `filter` (both stay lazy), `fold`, `any`, `all`, `find`, `count`, `zip(other)`, `to_list()`, `to_set()` and, for a generator of pairs, `to_map()`. `any`, `all` and `find` stop at the item that gives the answer: the ones after it are never computed. `zip` reads one item at a time and gives a list. A generator can be consumed only once; call `to_list()` to keep the items.

```destrier
fun text(number: Int) -> String { "{number}" }
fun add(total: Int, number: Int) -> Int { total + number }

squares = for n in 1..=5 { n * n }
print(squares.to_list().map(text).join(" "))
print((1..=100).fold(0, add))
fun is_beat(step: Int) -> Bool { step % 4 == 0 }
print((5..9).any(is_beat))
fun half(number: Int) -> Int { number / 2 }
print((0..6).map(half).to_set())
```

```text output
1 4 9 16 25
5050
true
Set(0, 1, 2)
```

### Sorting by several keys

A key that is a pair orders the items by its first part, then, for items equal there, by its second; `(a -> b) -> c` gives three keys. The parts may be of different types. A key that is a list compares item by item, and a list that is the start of another comes first.

```destrier
class Note {
    tick: Int
    pitch: Int
    name: String
}

fun by_time(note: Note) -> Pair<Int, Int> { note.tick -> note.pitch }
fun name_of(note: Note) -> String { note.name }
fun distance(pitch: Int) -> Int { (pitch - 63).absolute() }

notes = [Note(480, 64, "E"), Note(0, 67, "G"), Note(480, 60, "C"), Note(0, 60, "C")]
print(notes.sorted_by(by_time).map(name_of).join(" "))
last = notes.maximum_by(by_time)
print(last ? last.name : "none")
print([60, 62, 64, 65, 67].minimum_by(distance) ?? 0)
```

```text output
C G C E
E
62
```

## `Int`

`Int` has no limits: it grows as large as needed, so arithmetic never overflows. `/` and `%` give `Int ! DivisionByZero`, unless the divisor is a literal other than zero; in the same way `power(exponent)` gives `Int ! NegativeExponent`, unless the exponent is a literal. Division rounds toward zero and `%` keeps the sign of the left side (`-7 % 3` is `-1`).

| Method | Gives |
| --- | --- |
| `to_string()` | `String` |
| `to_float()` | `Float` |
| `absolute()` | `Int` |
| `power(exponent)` | `Int ! NegativeExponent`, or `Int` when the exponent is a literal (`2.power(10)`) |
| `minimum(other)`, `maximum(other)` | `Int` |
| `to_short()`, `to_short_with(digits)` | `String`: as `Float`'s (below) |
| `to_string_in(base)` | `String`: the digits in a base from 2 to 36, letters in lower case (`255.to_string_in(16)` is `ff`) |
| `bit_and(other)`, `bit_or(other)`, `bit_xor(other)` | `Int`: what `&`, `\|` and `^` call |
| `shift_left(count)`, `shift_right(count)` | `Int`: what `<<` and `>>` call |

A number is also written in base 16, 2 or 8: `0xff`, `0b1010`, `0o17`.

```destrier
big = 9223372036854775807 + 1
print(big)
print(big * big)
print((-7).absolute())
print(3.maximum(10))
print(2.power(10))
print(7 / 2)
print(-7 % 3)
print(match (10 / 0) {
    Failure(_) => -1
    succeeded => succeeded
})
```

```text output
9223372036854775808
85070591730234615865843651857942052864
7
10
1024
3
-1
-1
```

### Bits

`&`, `|`, `^`, `<<` and `>>` work on the bits of an `Int`. Each calls a method of its left side, so `a & b` is `a.bit_and(b)`, and a class that has the method takes the operator:

| Operator | Method | |
| --- | --- | --- |
| `a & b` | `bit_and` | The bits set in both |
| `a \| b` | `bit_or` | The bits set in either |
| `a ^ b` | `bit_xor` | The bits set in one only |
| `a << count` | `shift_left` | `a` times 2 to the power `count` |
| `a >> count` | `shift_right` | `a` divided by 2 to the power `count`, rounded down |

They bind tighter than comparisons and looser than `+` and `-`, in the order `<<` `>>`, then `&`, then `^`, then `|`: `flags & mask == 0` compares `flags & mask` with 0. Since an `Int` has no size, a negative number counts as having ones without end on its left, as in two's complement: `-1 & 0xff` is 255, and `-5 >> 1` is -3. For the same reason there is no "not": write `value ^ 0xff` for the bits of a byte. A negative count shifts the other way.

```destrier
// A MIDI variable-length number: seven bits a byte, the high bit on all but the last.
fun variable_length(value: Int) -> List<Int> {
    fun earlier(rest: Int, bytes: List<Int>) -> List<Int> {
        if rest == 0 {
            return bytes
        }
        earlier(rest >> 7, [rest & 0x7f | 0x80] + bytes)
    }
    earlier(value >> 7, [value & 0x7f])
}

class Rights {
    bits: Int

    fun bit_or(other: Rights) -> Rights {
        Rights(self.bits | other.bits)
    }
}

print(variable_length(480))
print(1 << 100)
print((0xf0 ^ 0xff).to_string_in(2))
print("ff".to_int(16) ?? 0)
print((Rights(0b01) | Rights(0b10)).bits)
```

```text output
[131, 96]
1267650600228229401496703205376
1111
255
3
```

### Functions as constants

A value shared by several functions or files is a function that takes nothing: `fun steps_per_bar() -> Int { 8 }`. When what such a function gives comes down to one number, text, `true` or `false` while the program is compiled (a literal, or operators on literals and on other such functions), each call of it is that literal. So dividing by it cannot fail when it is not zero, and `power` neither:

```destrier
fun steps_per_bar() -> Int { 8 }
fun ticks_per_step() -> Int { 120 }
fun ticks_per_bar() -> Int { steps_per_bar() * ticks_per_step() }

fun bar_of(tick: Int) -> Int { tick / ticks_per_bar() }

print(bar_of(2000))
print(2.power(steps_per_bar()))
```

```text output
2
256
```

This holds for functions declared at the top level of a file, imported ones included, whose body is that one expression; a method, or a function that works its value out in several statements, is called as usual.

## `Float`

A 64-bit floating point number, written `2.5`, or with an exponent: `1.5e3`, `2e-8`, `6.02E+23` (a number with an exponent is always a `Float`). It prints as the shortest text that reads back as the same number, always with a decimal point or an exponent: `3.0`, `0.1`, `1.5e+21`. Division by zero gives infinity or NaN.

| Method | Gives | Notes |
| --- | --- | --- |
| `to_string()` | `String` | |
| `to_string_with(decimals)` | `String` | Exactly `decimals` digits after the point, rounded half away from zero on the shortest form (`1.005` → `1.01`); never `-0.00` |
| `to_int()` | `Int ! FloatError` | Rounds toward zero; fails for infinity and NaN |
| `absolute()` | `Float` | |
| `square_root()` | `Float` | |
| `floor()`, `ceiling()`, `round()` | `Float` | `round` goes half away from zero |
| `power(exponent)` | `Float` | |
| `sine()`, `cosine()`, `tangent()` | `Float` | Of an angle in radians |
| `arc_sine()`, `arc_cosine()`, `arc_tangent()` | `Float` | An angle in radians (`asin`, `acos`, `atan`) |
| `exponential()` | `Float` | e to the power of the number |
| `log()`, `log10()` | `Float` | The natural and base 10 logarithms; `-inf` for 0, NaN below it |
| `minimum(other)`, `maximum(other)` | `Float` | |
| `to_short()`, `to_short_with(digits)` | `String` | Short enough to read at a glance: `digits` significant digits (3 by default), trailing zeros dropped, and a suffix for each thousand: `1.23K`, `45.6M`, `7.1B`, then `T`, `Qa`, `Qi`, `Sx`, `Sp`, `Oc`, `No` and `Dc` (10^33); past that, `1.23e36`. Rounding that reaches the next thousand takes its suffix: 999,999 is `1M`, never `1000K` |

Three functions belong to `Float` itself: `Float.pi()`, `Float.tau()` (two pi, a full turn) and `Float.arc_tangent2(y, x)`, the angle of the point (x, y) from the x axis, from -pi to pi (C's `atan2`). The functions of this table (sines, powers, logarithms and the others) give the same result, to the last digit, on every system and in a page, so what a program works out from a number can be worked out again elsewhere.

```destrier
// A point on a circle of radius 100, a quarter of a turn on, and back.
turn = 0.25 * Float.tau()
x = (100.0 * turn.cosine()).round()
y = (100.0 * turn.sine()).round()
print("{x} {y}")
print(Float.arc_tangent2(y, x) == Float.pi() / 2.0)
print(1.0.exponential().log())
print(1000.0.log10())
```

```text output
0.0 100.0
true
1.0
3.0
```

```destrier
print(2.0.square_root())
print(2.5.round())
print((-2.5).floor())
print(2.0.power(10.0))
print(0.1 + 0.2)
print(7.9.to_int()!)
print(match (1.0 / 0.0).to_int() {
    Failure(_) => 0
    succeeded => succeeded
})
print(3.to_float() / 2.0)
print((1.1 * 3.0).to_string_with(2))
print(2.5.to_string_with(0))
print("{1234567.0.to_short()} Ink, {999999.to_short()} lines, {4.71e15.to_short()} pages")
```

```text output
1.4142135623730951
3.0
-3.0
1024.0
0.30000000000000004
7
0
1.5
3.30
3
1.23M Ink, 1M lines, 4.71Qa pages
```

### `Decimal`

A `Float` is a binary number: `0.1 + 0.2` gives `0.30000000000000004`. The `decimal` module's `Decimal` keeps the digits as they are written, as many as needed, so amounts of money add up:

```destrier
from decimal import Decimal, decimal, total
from i18n import format_money

price = decimal("19.99")
tax = price.times_int(3).times(decimal("0.14975")).round(2)
print("{price.times_int(3)} and {tax} of tax")
fun shown(part: Decimal) -> String { format_money(part, "EUR", "fr") }
shares = decimal("10.00").share(3)
print(shares.map(shown).join(" + "))
print(total(shares) == decimal("10"))
```

```text output
59.97 and 8.98 of tax
3,34 € + 3,33 € + 3,33 €
true
```

| Function | Gives |
| --- | --- |
| `decimal("19.99")` | the number written; stops the program when it is not one, so keep it for numbers written in the program |
| `Decimal.parse(text)` | `Decimal ! DecimalError`, for any other text: an optional sign, digits, and perhaps a point and digits |
| `Decimal.from(n)`, `Decimal(1999, 2)` | an `Int`; an `Int` of cents (19.99) |
| `Decimal.from_float(f, places)` | `Decimal ! DecimalError`: the nearest with that many digits after the point |
| `plus`, `minus`, `times`, `times_int(count)` | exact arithmetic: nothing is rounded |
| `divided_by(other, places)` | `Decimal ! DivisionByZero`, rounded to `places` digits after the point |
| `share(parts)` | a list of that many amounts, as equal as can be, that add up to this one |
| `round(places = 0)`, `round_even(places = 0)` | half away from zero, as on a bill; half to the even digit |
| `floor(places = 0)`, `ceiling(places = 0)` | the nearest at or below, at or above |
| `negated()`, `absolute()`, `is_zero()`, `is_negative()` | |
| `compare`, `equals`, `is_less_than`, `is_more_than`, `minimum`, `maximum` | comparing; 2.5 equals 2.50, and `==` works |
| `to_string()`, `to_float()`, `to_int()` | every digit it has (`2.50` stays `2.50`); the nearest `Float`; rounded toward zero |
| `total(amounts)` | the sum of a list |

A `Decimal` is text in JSON (`"19.99"`), since most readers would take a number for a float. In a database, `price: Decimal(2)` is a column with two digits after the point ([columns](sql.md#declaring-a-database)). To write numbers for people, with separators and currencies, see [numbers and money](i18n.md#numbers-and-money).

## Big numbers: `BigFloat`

Idle and incremental games let numbers grow far past `1.8e308`, where a `Float` becomes `inf`. The `bignum` module's `BigFloat` keeps a number as a mantissa from 1 to under 10 and a power of ten that is an `Int`, the way break_infinity.js does. It has about the same 15 significant digits as a `Float` and a range that never runs out. It is not for money: that is [`Decimal`](#decimal).

| Function | Gives |
| --- | --- |
| `BigFloat.from(f)`, `BigFloat.from_int(n)` | the number a `Float` or `Int` holds |
| `BigFloat.of(mantissa, exponent)` | mantissa × 10^exponent, with any mantissa |
| `BigFloat.zero()`, `BigFloat.one()` | 0 and 1 |
| `plus`, `minus`, `times`, `divided_by` | arithmetic with another `BigFloat` (dividing by zero gives `inf`, as a `Float` does) |
| `power(f)` | the number to a `Float` power |
| `negated()`, `absolute()`, `floor()` | as on `Float` |
| `log10()` | the base-10 logarithm, as a `Float` |
| `compare(other)`, `equals(other)`, `is_less_than`, `is_more_than`, `minimum`, `maximum` | comparing |
| `to_float()` | the nearest `Float` (`inf` past its range) |
| `to_short()`, `to_short_with(digits)` | `"1.23M"` as `Float.to_short()` gives it, then `"4.63e303"` |
| `to_string()` | `"1500.0"`, then `"1e+1000"` past a `Float`'s range |

A `BigFloat` is a plain class, so `to_json` saves it as `{"mantissa":...,"exponent":...}` and `parse<BigFloat>` reads it back.

```destrier
from bignum import BigFloat

// A building whose price grows by 15% with each one owned.
fun price(owned: Int) -> BigFloat {
    BigFloat.from(15.0).times(BigFloat.from(1.15).power(owned.to_float()))
}

print(price(10).to_short())
print(price(10000).to_short())
print(price(10000).to_float())
print(price(10000).is_more_than(price(9999)))
print(BigFloat.of(2.5, 1000).times(BigFloat.from(4.0)).to_string())
```

```text output
60.7
1.43e608
inf
true
1e+1001
```

## `Bool`

`true` and `false`, with `&&`, `||` and `!`. `to_string()` gives `"true"` or `"false"`. An `if` condition must be a `Bool` (or a value with a `to_bool()` method); nothing else counts as true or false.

## Built-in errors

| Class | Fields | Prints as |
| --- | --- | --- |
| `IndexError` | `index: Int`, `length: Int` | `index 5 is out of bounds for a list of length 2` |
| `KeyError` | `key: String` | `key not found: Bob` |
| `DivisionByZero` | `dividend: Int` | `division by zero` |
| `FloatError` | `value: Float` | `infinity has no Int value` |
| `NegativeExponent` | `exponent: Int` | `negative exponent` |
| `FileError` | `path: String`, `message: String` | `notes.txt: No such file or directory` |
| `TextError` | `position: Int` | `not UTF-8 text at byte 1` |
