# TOML settings

`from toml import parse, Toml, Document, TomlError`

The `toml` module reads [TOML](https://toml.io) 1.1, the format of `destrier.toml` and of many programs' settings, and changes a file while keeping its comments, its empty lines and the order of its keys. It works on texts and touches no file by itself; it works in pages too.

```destrier
from toml import parse, Toml

text = "# The app.
name = \"weather\"

[bundle]
version = \"1.1.0\"  # raised by hand
sizes = [16, 32]
"
settings = parse(text)!
version = settings.get(["bundle", "version"]) ?? Toml.Text("0.0.0")
print(version.as_text() ?? "")

changed = settings
    .set(["bundle", "version"], Toml.Text("1.2.0"))!
    .set(["bundle", "icon"], Toml.Text("icon.png"))!
print(changed.text)
```

```text output
1.1.0
# The app.
name = "weather"

[bundle]
version = "1.2.0"  # raised by hand
sizes = [16, 32]
icon = "icon.png"

```

`parse(text)` gives a `Document ! TomlError`. A `TomlError` has a `message`, and the `line` and `column` it is about, from 1; the line is 0 when a change can't be made.

| On a `Document` | Gives | |
| --- | --- | --- |
| `text` | `String` | The whole text, to write to a file |
| `values` | `Toml` | Everything in it, as one table |
| `get(path)` | `Toml?` | The value at a path of keys, such as `["bundle", "version"]` |
| `set(path, value)` | `Document ! TomlError` | The document with this value there |
| `remove(path)` | `Document` | The document without that key or table; the same one when there is none |

`Document()` is an empty document, to write a new file.

- **`set` on a key that is there** changes its value and nothing else on its line. An array written over several lines becomes one line.
- **`set` on a new key** adds it after the last key of its table, and adds the table at the end of the text when there is none.
- **`set` fails** on a table (set its keys instead, or remove it first), under a value that is not a table, on a list of tables (`[[name]]`), and for a `Moment` that is not a date or a time.
- **`remove`** takes out the key's lines, or a table with everything in it. Comments on lines of their own stay, except inside a removed table.

## Values

`Toml` is an enum with a variant for each kind of value:

| Variant | In TOML | Read with |
| --- | --- | --- |
| `Toml.Text(value)` | `"text"`, `'text'`, `"""..."""` | `as_text()` |
| `Toml.Integer(value)` | `42`, `0xff`, `1_000` | `as_int()`, `as_number()` |
| `Toml.Number(value)` | `0.5`, `1e6`, `inf` | `as_number()` |
| `Toml.Boolean(value)` | `true` | `as_bool()` |
| `Toml.Moment(text)` | `2026-12-26`, `08:30:00`, `2026-12-26T08:30:00Z` | its `text`, as written: `Date.parse(text)` and the others of [`time`](random-and-time.md) read it |
| `Toml.Array(items)` | `[1, 2]`, `[[name]]` | `as_array()` |
| `Toml.Table(fields)` | `[name]`, `{ a = 1 }` | `as_table()`, a list of pairs; `get(path)` |

Each `as_...` gives `none` for another kind of value. `to_string()` writes a value as it goes after a `=`, on one line.

To read settings into a class, `to_json()` gives the same value as [JSON](json.md):

```destrier
from json import parse as parse_json
from toml import parse

class Settings {
    name: String
    ports: List<Int>
    debug: Bool = false
}

document = parse("name = 'shop'\nports = [8000, 8001]")!
settings = parse_json<Settings>("{document.values.to_json()}")!
print("{settings.name} {settings.ports} {settings.debug}")
```

```text output
shop [8000, 8001] false
```
