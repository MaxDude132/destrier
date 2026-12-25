# JSON

```destrier
from json import parse, to_json, Json, JsonError
```

The `json` module reads and writes JSON in two ways:

- **Into your own classes.** `parse<User>(text)` reads JSON into a `User`, field by field, and `to_json(user)` writes one. The compiler generates the code from the class's fields.
- **Into a `Json` value.** `parse(text)` reads any JSON into the `Json` enum, for data whose shape is not known in advance.

| Function | Gives |
| --- | --- |
| `parse<T>(text)` | `T ! JsonError` |
| `parse(text)` | `Json ! JsonError` |
| `to_json(value)` | `String`, compact, with no spaces |

## Typed reading and writing

```destrier
from json import parse, to_json

class Address {
    city: String
    country: String
}

class User {
    name: String
    age: Int
    tags: List<String>
    address: Address
    email: String?
}

text = "\{\"name\": \"Ada\", \"age\": 36, \"tags\": [\"admin\"], \"address\": \{\"city\": \"London\", \"country\": \"UK\"}, \"extra\": true}"
user = parse<User>(text)!
print(user.address.city)
print(user.email ?? "no email")
print(to_json(user.with(age = 37)))
```

```text output
London
no email
{"name":"Ada","age":37,"tags":["admin"],"address":{"city":"London","country":"UK"},"email":null}
```

`{` opens an interpolation in a Destrier string, so a literal brace is written `\{`. JSON usually comes from a file or a web response rather than a literal.

What can be read and written:

| Destrier type | JSON |
| --- | --- |
| `Int`, `Float` | Number. An `Int` needs a whole number (`2.0` is fine, `2.5` is not) |
| `Bool` | `true`, `false` |
| `String` | String |
| `T?` | The value, or `null`; a missing key reads as `none`, and `none` writes `null` |
| `List<T>`, `Set<T>` | Array |
| `Map<String, T>`, `Map<Int, T>` | Object; an `Int` key is written as text, `{"3": true}`, and read back from it (`-3`, not `03` or `3.0`) |
| A class made of these, generic and recursive ones included | Object, field by field in declaration order; a field with a default value may be left out |
| A shape made of these (`type Problem = { message: String  fun status() -> Int }`) | Written only: an object of the fields the shape requires |
| An enum made of these (not generic) | When no variant has fields, the variant's name: `"Open"`. Otherwise an object with the variant's name under `"type"` and its fields: `{"type": "Circle", "radius": 1.5}`, `{"type": "Empty"}`. Reading takes either form |
| `Uuid` (from [`uuid`](hashes-and-ids.md#uuids)) | String, lowercase: `"0192f1c4-7e3a-7b1e-9c4d-5a6b7c8d9e0f"`; read in either case |
| `Date`, `Time`, `DateTime`, `Instant` (from [`time`](random-and-time.md)) | String in ISO 8601 form, as their `to_string` writes and their `parse` reads: `"2026-12-14"`, `"09:30:00"`, `"2026-12-14T09:30:00"`, `"2026-12-14T09:30:00Z"`. An `Instant` is read with any offset (`+01:00`) and written in UTC |
| `Json` | Anything |

Anything else (functions, generators, generic enums, maps with other keys) is a compile error at the call, naming the field at fault.

Field names match JSON keys only when they are spelled exactly the same: a field `user_name` reads the key `user_name`, not `userName`. For other spellings, read a `Json` value and pick the keys by hand.

Reading is strict. Extra keys are ignored, but a missing key is an error unless the field is optional or has a default value (`pinned: Bool = false` reads a missing `pinned` as `false`), and so is a value of the wrong kind or a name that is not one of an enum's variants. The error is a `JsonError { path, message, also }`, where the path starts at `$` and adds `.key` and `[index]` steps. Every field of an object is read before the first problem is reported, so when several fields are wrong, `also` holds the others (the first is the error itself):

```destrier
from json import parse, JsonError

class Item {
    name: String
    count: Int
}

class Order {
    items: List<Item>
}

print(match parse<Order>("\{\"items\": [\{\"name\": \"pen\", \"count\": 2}, \{\"name\": 3, \"count\": 1}]}") {
    Failure(error) => error.to_string()
    order => "{order.items.length()} items"
})
print(match parse<Item>("\{\"name\": \"pen\"}") {
    Failure(error) => error.to_string()
    item => item.name
})
print(match parse<Item>("\{\"name\": \"pen\", \"count\": 2.5}") {
    Failure(error) => error.to_string()
    item => item.name
})
print(match parse<Item>("\{\"name\": 7}") {
    Failure(error) => "{error}; {error.also.length()} more: {error.also.map(text).join(", ")}"
    item => item.name
})

fun text(error: JsonError) -> String {
    error.to_string()
}
```

```text output
$.items[1].name: expected text, found the number 3
$.count: expected a whole number, found null or nothing
$.count: expected a whole number, found the number 2.5
$.name: expected text, found the number 7; 1 more: $.count: expected a whole number, found null or nothing
```

When writing, whole numbers print without a fraction, infinity prints as `1e999` and minus infinity as `-1e999` (too big for any double, so `parse`, JavaScript's `JSON.parse` and Python's `json` read them back as infinity), NaN prints as `null` (JSON has no form for it, and `parse` refuses it for a `Float`, so a NaN that was saved is found when it is read, not taken for a number), and text escapes `"`, `\` and control characters. `Int`s beyond 2^53 lose precision when read back, since JSON numbers are read as `Float`s.

## The `Json` enum

```
enum Json {
    Null
    Boolean { value: Bool }
    Number { value: Float }
    Text { value: String }
    Array { items: List<Json> }
    Object { fields: List<Pair<String, Json>> }
}
```

Objects keep their keys in the order of the text.

| Method | Gives | Notes |
| --- | --- | --- |
| `get(key)` | `Json` | `Json.Null` for a missing key or a value that is not an object, so lookups chain |
| `at(index)` | `Json` | `Json.Null` past the end or for a value that is not an array |
| `as_text()` | `String?` | |
| `as_number()` | `Float?` | |
| `as_int()` | `Int?` | Only for a number without a fraction |
| `as_bool()` | `Bool?` | |
| `as_array()` | `List<Json>?` | |
| `as_object()` | `List<Pair<String, Json>>?` | |
| `is_null()` | `Bool` | |
| `to_string()` | `String` | Compact JSON |
| `pretty(indent)` | `String` | JSON over several lines, indented by `indent` spaces a level |

```destrier
from json import parse, Json

fun key_of(field: Pair<String, Json>) -> String { field.first }

data = parse("\{\"name\": \"Ada\", \"langs\": [\"en\", \"fr\"], \"address\": \{\"city\": \"London\"}}")!
print(data.get("address").get("city").as_text() ?? "unknown")
print(data.get("address").get("zip").as_text() ?? "unknown")
print(data.get("langs").at(1).as_text() ?? "")
print((data.as_object() ?? []).map(key_of).join(", "))
print(match data.get("langs") {
    Json.Array { items } => "{items.length()} languages"
    _ => "not a list"
})

yes: Json = Json.Boolean(true)
three: Json = Json.Number(3.0)
built = Json.Object(fields = ["ok" -> yes, "count" -> three])
print(built)
print(built.pretty(2))
```

```text output
London
unknown
fr
name, langs, address
2 languages
{"ok":true,"count":3}
{
  "ok": true,
  "count": 3
}
```

`Json` values are ordinary enum values: build them with the variant constructors and take them apart with `match`. A list mixing variants needs its values typed as `Json` (as `yes` and `three` are above), or the compiler only sees what the variants have in common.
