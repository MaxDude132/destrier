# Maps, sets and pairs

`Map`, `Set` and `Pair` are built in and need no import. Like every Destrier value they never change: `with`, `without` and the other methods return a new map or set.

They print the way they are written, when their parts can be printed: `Map("a" -> 1, "b" -> 2)`, `Set(1, 2)`, `"Ada" -> 36`. Strings inside are quoted, and a pair inside a pair is put in parentheses.

```destrier
print(Map("b" -> 2, "a" -> 1))
print(Set(3, 1))
print("Ada" -> 36)
```

```text output
Map("a" -> 1, "b" -> 2)
Set(1, 3)
"Ada" -> 36
```

## `Pair<A, B>`

`a -> b` makes a `Pair` with the fields `first` and `second`. It works anywhere, not only in maps. `Pair(a, b)` builds one too.

Two pairs are `==` when their first parts are, and their second. A list of pairs sorts by the first parts, then the second (`sorted()`, `minimum()`, `maximum()`).

`->` binds looser than arithmetic and `??` and tighter than comparisons, so `"a" -> 1 + 2` is `"a" -> 3`. It does not chain: write `(a -> b) -> c`.

```destrier
pair = "Ada" -> 36
print(pair.first)
print(pair.second + 1)
swapped = pair.second -> pair.first
print(swapped.second)
```

```text output
Ada
37
Ada
```

## `Map<K, V>`

A map is built by passing its entries to `Map`: `Map("Ada" -> 36, "Bo" -> 9)`. An empty map needs its type written: `empty: Map<String, Int> = Map()`. A later entry with the same key wins.

Keys must be `Int`, `Float`, `String` or `Bool`, a class with `equals` and `compare` methods (below), or a pair or a list of these: `Map((0 -> 36) -> "kick")`. Maps are ordered by key, so `keys()`, `values()` and `entries()` always come out sorted, never in an order that depends on hashing or insertion.

| Method | Gives | Notes |
| --- | --- | --- |
| `map[key]` | `V ! KeyError` | Fails when the key is missing |
| `get(key)` | `V?` | `none` when the key is missing |
| `contains_key(key)` | `Bool` | |
| `length()` | `Int` | |
| `is_empty()` | `Bool` | |
| `with(key, value)` | `Map<K, V>` | Adds or replaces one entry |
| `without(key)` | `Map<K, V>` | |
| `with_all(other)` | `Map<K, V>` | The other map's values win |
| `keys()` | `List<K>` | Sorted |
| `values()` | `List<V>` | In the order of their keys |
| `entries()` | `List<Pair<K, V>>` | Sorted by key |

A list of pairs becomes a map with `to_map()`. A `for` over a map goes through `entries()`: one `Pair` per entry, in key order. A `for` statement whose items run one after the other walks the map itself, so no list of every entry is made first. Updating a value with what a lookup of the same key just gave (`counts.with(word, (counts.get(word) ?? 0) + 1)`) does not search the map a second time when nothing else holds it. Two maps are `==` when they hold the same keys with `==` values; two sets when they hold the same items.

```destrier
prices = Map("tea" -> 3, "cake" -> 5)
for entry in prices {
    print("{entry.first}: {entry.second}")
}
print(prices == Map("cake" -> 5).with("tea", 3))
print(Set(1, 2) == Set(2, 1, 2))
```

```text output
cake: 5
tea: 3
true
true
```


```destrier
fun describe(entry: Pair<String, Int>) -> String {
    "{entry.first}={entry.second}"
}

ages = Map("Zoé" -> 30, "Ada" -> 36, "Bo" -> 9)
print(ages["Ada"]!)
print(ages.get("Eve") ?? 0)
print(match ages["Eve"] {
    Failure(error) => error.to_string()
    age => "{age}"
})
print(ages.keys().join(", "))
older = ages.with("Bo", 10).without("Zoé")
print(older.entries().map(describe).join(" "))
print(ages.length())                      // ages itself did not change
print(ages.with_all(Map("Ada" -> 1, "Eve" -> 2)).entries().map(describe).join(" "))
print(["x" -> 1, "y" -> 2].to_map().contains_key("y"))
```

```text output
36
0
key not found: Eve
Ada, Bo, Zoé
Ada=36 Bo=10
3
Ada=1 Bo=9 Eve=2 Zoé=30
true
```

A common way to build a map from a list is to turn each item into a pair, then call `to_map()`:

```destrier
class User {
    id: Int
    name: String
}

fun by_id(user: User) -> Pair<Int, User> { user.id -> user }

users = [User(7, "Ada"), User(3, "Bo")]
index = users.map(by_id).to_map()
print(index[7]!.name)
print(index.keys().length())
```

```text output
Ada
2
```

## `Set<T>`

A set is built by passing its items to `Set`: `Set("red", "green")`. Duplicates are kept once. Items must be `Int`, `Float`, `String` or `Bool`, a class with `equals` and `compare`, or a pair or a list of these, and come out sorted. Pairs are ordered by their first part, then their second; lists by their first items that differ.

| Method | Gives |
| --- | --- |
| `contains(item)` | `Bool` |
| `length()`, `is_empty()` | `Int`, `Bool` |
| `with(item)`, `without(item)` | `Set<T>` |
| `union(other)`, `intersection(other)`, `difference(other)` | `Set<T>` |
| `to_list()` | `List<T>`, sorted |

A list or a generator becomes a set with `to_set()`.

```destrier
fun text(number: Int) -> String { "{number}" }

colors = Set("red", "green", "red")
print(colors.length())
print(colors.contains("blue"))
warm = Set("red", "orange")
print(colors.union(warm).to_list().join(" "))
print(colors.intersection(warm).to_list().join(" "))
print(colors.difference(warm).to_list().join(" "))
print([3, 1, 3, 2, 1].to_set().to_list().map(text).join(" "))
print([0 -> 42, 0 -> 36, 0 -> 42].to_set())
```

```text output
2
false
green orange red
red
green
1 2 3
Set(0 -> 36, 0 -> 42)
```

## Classes as keys

A class can be a map key or a set item when it has both `fun equals(other: C) -> Bool` and `fun compare(other: C) -> Int`. `compare` gives a negative number when `self` comes first, zero when the two are the same key, and a positive number when `self` comes after; the map is ordered by it, and two keys are the same key when it gives zero, so it should agree with `equals`. The same two methods let `sorted()`, `minimum()` and `maximum()` take a list of the class.

```destrier
class Point {
    x: Int
    y: Int

    fun equals(other: Point) -> Bool { self.x == other.x && self.y == other.y }
    fun compare(other: Point) -> Int {
        if self.x != other.x { self.x - other.x } else { self.y - other.y }
    }
    fun to_string() -> String { "({self.x}, {self.y})" }
}

labels = Map(Point(2, 1) -> "east", Point(0, 0) -> "origin")
print(labels[Point(0, 0)]!)
print(labels.keys())
print(Set(Point(1, 1), Point(1, 1)).length())
print([Point(3, 0), Point(1, 2)].sorted())
```

```text output
origin
[(0, 0), (2, 1)]
1
[(1, 2), (3, 0)]
```

Both methods can be declared without a body: the compiler then writes them, comparing the fields one after another, in the order they are declared. A field that cannot be compared (a function, say) is an error. Declaring them is what makes a class comparable: a class without them never is.

```destrier
class Version {
    major: Int
    minor: Int

    fun equals(other: Version) -> Bool
    fun compare(other: Version) -> Int
}

names = Map(Version(1, 10) -> "new", Version(1, 9) -> "old")
print(names.values())
print(Version(2, 0) == Version(2, 0))
```

```text output
["old", "new"]
true
```

## Enums as keys

An enum is a map key, a set item and can be sorted with nothing to declare, when its fields can. Values come in the order of the variants, then of their fields.

```destrier
enum Level {
    Low
    High
    Custom { value: Int }
}

counts = Map(Level.High -> 2, Level.Custom(7) -> 1, Level.Low -> 5)
print(counts[Level.High]!)
print(counts.values())
print(Set(Level.Low, Level.Low).length())
```

```text output
2
[5, 2, 1]
1
```
