# CSV tables

`from csv import parse_rows, parse_records, to_csv, records_to_csv, CsvError`

The `csv` module reads and writes tables as text, the way spreadsheets and databases exchange them. It works on texts, so it fits files, requests and uploads alike, and works in pages too.

| Function | Gives | |
| --- | --- | --- |
| `parse_rows(text, separator = ",")` | `List<List<String>> ! CsvError` | The cells of each row |
| `parse_records(text, separator = ",")` | `List<Map<String, String>> ! CsvError` | The first row names the columns; each other one is a map from a column's name to its cell |
| `to_csv(rows, separator = ",")` | `String` | The text of a `List<List<String>>` |
| `records_to_csv(columns, records, separator = ",")` | `String` | A first row with the columns, then their values in each record |

```destrier
from csv import parse_records, to_csv

class Person {
    name: String
    born: Int?
}

text = "name,born\nAda Lovelace,1815\n\"Hopper, Grace\",1906\n"
fun person(record: Map<String, String>) -> Person {
    Person(record.get("name") ?? "", (record.get("born") ?? "").to_int())
}
people = parse_records(text)!.map(person)
for person in people {
    print("{person.name}: {person.born ?? 0}")
}

fun cells(person: Person) -> List<String> {
    [person.name.uppercase(), "{person.born ?? 0}"]
}
print(to_csv([["NAME", "BORN"]] + people.map(cells)).replace("\r", ""))
```

```text output
Ada Lovelace: 1815
Hopper, Grace: 1906
NAME,BORN
ADA LOVELACE,1815
"HOPPER, GRACE",1906

```

- **A cell between quotes** may hold the separator, line breaks and quotes, each written twice: `"says ""hi"""`. `to_csv` puts quotes around the cells that need them and no others.
- **Lines** end with `\n` or `\r\n` when read, and `\r\n` when written, as spreadsheets expect. Empty lines are skipped, and so is the mark (BOM) some spreadsheets start a file with.
- **The separator** is `;` in the files spreadsheets write in much of Europe, and `"\t"` in tab-separated ones.
- **A `CsvError`** has a `message` and the `line` it is about: a quote that is never closed, a quote in the middle of a cell, or a row with more cells than there are columns.
