# Regular expressions

The `regex` module finds, checks, replaces and splits text by pattern. Patterns use the syntax of RE2, Go and Rust, and matching always takes time in proportion to the length of the text, whatever the pattern: a pattern cannot hang a server on a crafted input. That is why there are no backreferences (`\1`), which need backtracking. Lookaround (`(?=...)`, `(?<=...)`) is there, kept linear: see [Lookaround](#lookaround).

Write patterns as raw strings, `r"..."`: their backslashes and braces are kept as written, where a plain string would read `\d` as an unknown escape and `{4}` as an interpolation.

```destrier
from regex import Regex

date = Regex(r"(?<year>\d{4})-(?<month>\d{2})-(?<day>\d{2})")
found = date.find("Invoice due 2026-12-16, sent 2026-11-30")
found? {
    print(found.text())
    print("{found.start()}..{found.end()}")
    print(found.named("year") ?? "")
    print(found.group(2) ?? "")
} else {
    print("no date")
}
print(date.matches("2026-12-16"))
print(date.matches("on 2026-12-16"))
print(date.found_in("on 2026-12-16"))
```

```text output
2026-12-16
12..22
2026
12
true
false
true
```

`Regex(...)` with a literal pattern is checked when the program is compiled:

```destrier error
from regex import Regex

dates = Regex(r"(\d{4})-(\d{2}")
```

```text output
error: not a valid pattern: a `(` is not closed by `)` (at character 8)
 --> example.dst:3:15
  |
3 | dates = Regex(r"(\d{4})-(\d{2}")
  |               ^^^^^^^^^^^^^^^^^ this pattern
  = help: patterns use the syntax of RE2, Go and Rust (see the regex module's page)

1 error found in example.dst
```

## `Regex`

| Method | Gives | Notes |
| --- | --- | --- |
| `Regex(pattern)` | `Regex` | A literal pattern is checked by the compiler; a pattern built while running that is not valid makes the methods panic |
| `Regex.parse(pattern)` | `Regex ! RegexError` | For patterns read or built while the program runs |
| `Regex.escape(text)` | `String` | A pattern matching exactly `text` |
| `matches(text)` | `Bool` | The pattern matches the whole text |
| `found_in(text)` | `Bool` | The pattern matches somewhere in the text |
| `find(text)` | `Match?` | The first match |
| `find_from(text, start)` | `Match?` | The first match starting at character `start` or after it; `^` and `\b` still see the text before |
| `find_all(text)` | `List<Match>` | Every match, none overlapping the one before; an empty match right after another is skipped |
| `replace(text, replacement)` | `String` | Every match replaced; `$1` is group 1, `$name` a named group, `$0` the whole match, `$$` a `$`; `${1}` and `${name}` end the name, as in `${1}st` |
| `replace_first(text, replacement)` | `String` | Only the first match replaced |
| `replace_with(text, replacement)` | `String` | Each match replaced by `replacement(match)`, a `(Match) -> String` |
| `split(text)` | `List<String>` | The pieces between matches |
| `group_names()` | `List<String>` | One per group, `""` for a group without a name |

The first match is the leftmost one; among the matches starting there, it is the one Perl and Python would choose (`a|ab` finds `a` in `ab`, and `.+?` is lazy).

## `Match`

| Method | Gives | Notes |
| --- | --- | --- |
| `text()` | `String` | The text matched |
| `start()`, `end()` | `Int` | Where it starts, and the position of the character after it, in characters |
| `group(number)` | `String?` | Groups are counted from 1 by their `(`, 0 being the whole match; `none` for a group that took no part (`(a)\|b` matching `b`) or does not exist |
| `named(name)` | `String?` | The group written `(?<name>...)` or `(?P<name>...)` |
| `groups()` | `List<String?>` | Every group, from group 1 |

```destrier
from regex import Regex, Match

fun text_of(found: Match) -> String {
    found.text()
}

fun initials(found: Match) -> String {
    found.text().slice(0, 1).uppercase()
}

words = Regex(r"\w+")
print(words.find_all("Ça va, Ηλίας?").map(text_of))
date = Regex(r"(?<year>\d{4})-(\d{2})-(\d{2})")
print(date.replace("2026-12-16 and 2027-01-02", "$3/$2/$year"))
print(date.replace_first("2026-12-16 and 2027-01-02", "[$0]"))
print(words.replace_with("grand old duke", initials))
print(Regex(r"\s*[,;]\s*").split("red, green;blue ,  black"))
```

```text output
["Ça", "va", "Ηλίας"]
16/12/2026 and 02/01/2027
[2026-12-16] and 2027-01-02
G O D
["red", "green", "blue", "black"]
```

## Patterns built while the program runs

```destrier
from regex import Regex, RegexError

fun search(pattern: String, text: String) -> Bool ! RegexError {
    Regex.parse(pattern)!.found_in(text)
}

print(search(r"colou?r", "What colour?")!)
match search(r"(\d+", "12") {
    Failure(error) => print("bad pattern: {error}")
    found => print(found)
}
print(Regex.escape("1+1=2?"))
print(Regex(Regex.escape("1+1=2?")).matches("1+1=2?"))
```

```text output
true
bad pattern: a `(` is not closed by `)` (at character 0)
1\+1=2\?
true
```

## Syntax

| Pattern | Matches |
| --- | --- |
| `a`, `\.`, `\\`, `\n`, `\t`, `\x41`, `\x{1F600}` | That character |
| `.` | Any character but `\n` (any with the `s` flag) |
| `[abc]`, `[a-z]`, `[^0-9]` | A character of the set, or not of it |
| `\d`, `\D` | An ASCII digit, or not |
| `\w`, `\W` | A letter, digit or `_` (letters of the Latin, Greek, Cyrillic and other main scripts, with their accents), or not |
| `\s`, `\S` | White space (ASCII and Unicode spaces), or not |
| `^`, `$` | The start or end of the text (of a line with the `m` flag) |
| `\A`, `\z` | The start or end of the text, always |
| `\b`, `\B` | A boundary between a `\w` character and another, or not |
| `x*`, `x+`, `x?` | 0 or more, 1 or more, 0 or 1, as many as can be |
| `x{3}`, `x{2,}`, `x{2,5}` | Exactly, at least, between (counts up to 1000) |
| `x*?`, `x+?`, `x??`, `x{2,5}?` | The same, as few as can be |
| `(x)`, `(?<name>x)`, `(?P<name>x)` | A group, numbered and maybe named |
| `(?:x)` | A group that is not captured |
| `x\|y` | `x` or `y`, trying `x` first |
| `(?=x)`, `(?!x)` | Lookahead: what follows matches `x`, or does not; takes no characters |
| `(?<=x)`, `(?<!x)` | Lookbehind: what comes before matches `x`, or does not; takes no characters |
| `(?i)`, `(?m)`, `(?s)`, `(?x)`, `(?i:x)`, `(?-i)` | Flags for the rest of the group, or for `x`: `i` ignores case (Latin, Greek and Cyrillic letters), `m` makes `^` and `$` match at line ends, `s` lets `.` match `\n`, `x` ignores spaces and `#` comments in the pattern |

Text is matched character by character, and positions are counted in characters, as `String.slice` counts them. Not supported, each with its own error: backreferences, possessive quantifiers (`a*+`), POSIX classes (`[[:alpha:]]`) and `\Z`.

### Lookaround

A lookaround checks the text around a position without taking it into the match: `\w+(?=!)` finds words followed by `!` without the `!`, `(?<=\$)\d+` amounts after a `$`, `\b(?!the)\w+` words that do not start with "the". Lookbehind takes any pattern, of any length, and lookarounds nest.

```destrier
from regex import Regex

fun text(found: regex.Match) -> String {
    found.text()
}

print(Regex(r"(?<=\$)\d+").find_all("cost $12, then 30, then $7").map(text))
print(Regex(r"^(?=.*\d)(?=.*[a-z]).{8,}$").matches("secret42word"))
print(Regex(r"\B(?=(\d{3})+$)").replace("1234567", ","))
```

```text output
["12", "7"]
true
1,234,567
```

Matching stays linear: before a search, each lookaround is worked out once for every position of the text, in one pass over it (backward for lookahead, forward for lookbehind), so a pattern with lookaround costs a pass more per lookaround, never a search per position. Groups inside a lookaround capture nothing: their `group(n)` is always none.

## Raw strings

`r"..."` is a string written as it is: no escapes and no interpolation, so a backslash is a backslash and a brace is a brace. `r#"..."#` may hold `"`, and ends at `"#` (add more `#` for text holding `"#`). They are useful for patterns, Windows paths and pieces of JSON or SQL.

```destrier
print(r"C:\Users\ada\{notes}.txt")
print(r#"She said "hi" \n"#)
```

```text output
C:\Users\ada\{notes}.txt
She said "hi" \n
```
