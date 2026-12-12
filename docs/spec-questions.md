# Spec questions from the parser

The V1 spec left these points open or ambiguous. The parser makes the choice described under each one so it can move forward. Each choice is small to change if the answer differs.

## Not specified

1. **List literals.** The spec has `List<T>` and `list[index]` but no way to write a list. The parser accepts `[1, 2, 3]`, with an optional trailing comma.

2. **Function types.** `numbers.map(square)` passes a function, but the spec has no syntax for the type of a parameter that takes one. The parser accepts `fun(Int, Int) -> Int`, and `fun(Int)` for a function returning Unit.

3. **Operator precedence.** The spec lists operators but not their precedence. From loosest to tightest, the parser uses: `value ? a : b`, then `??`, `||`, `&&`, comparisons and `is`, ranges, `+ -`, `* / %`, unary `- !`, and postfix (calls, `.field`, `[index]`, `value?`). `??` and `? :` group to the right. Comparisons cannot be chained (`a < b < c` is an error suggesting `a < b && b < c`), and neither can ranges.

4. **Statements outside functions.** Several spec examples are written at the top level (`max = User(...)`, `describe(42)`), but V1 programs start at `main`. The parser accepts top-level statements and keeps them in the tree; a later phase has to decide whether they are allowed (script style) or rejected.

5. **Strings across lines.** The spec does not say whether a string can contain a raw line break. The parser rejects it and suggests `\n`.

6. **Literal patterns.** The spec lists `0`, `"yes"` and `true`. The parser also accepts negative numbers (`-1`, `-10..0`) and floats (`3.5`). Range patterns need whole numbers.

7. **Mixing named and positional arguments.** `add(1, b = 2)` parses; whether it is allowed is left to the type checker.

8. **Fields with defaults.** Not mentioned; the parser rejects `name: String = "x"` in a class with a message saying defaults are not in V1.

## Ambiguous

9. **`value? {` in conditions.** In `if parse_age(text)? { ... }`, the `? {` could start a presence block or pass a failure up before the `if` body. In an `if` condition, a `match` subject and a `for` iterable, the parser reads it as pass-up followed by the body. Everywhere else `value? { }` is a presence block.

10. **Destructuring after `is` in a condition.** `if user is User { name, .. } { ... }` has the same problem: the first `{` could start the pattern or the body. In conditions, the parser does not read `Name {` as a destructuring pattern, so the `{` starts the body. Use `match` to destructure.

11. **Type operator grouping.** `User? ! DatabaseError` is read as `(User?) ! DatabaseError`, and `A & B ! E` as `(A & B) ! E`: `?` binds tightest, then `&`, then `!`. A type can have one `!`.

12. **Line continuation.** The spec continues a statement after an open bracket or a trailing binary operator. The parser also continues when the next line starts with `.` (for method chains) and accepts `else` on the line after a closing `}`. A line starting with `?` or `:` does not continue a `value ? a : b`; put `?` and `:` at the end of the line instead.

13. **Separators.** Match arms are separated by new lines only, as in the spec. Shape members accept new lines or commas, so a small shape fits on one line: `{ x: Int, y: Int }`.

## Spec text

14. The Build order section still says the compiler is planned in Rust with inkwell "(not yet confirmed)", while the Decisions table says it is confirmed.
