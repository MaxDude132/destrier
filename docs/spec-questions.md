# Spec questions

Points the V1 spec left open or ambiguous, found while writing the compiler. Each answer below was decided by Maxime and is reflected in the compiler and the spec.

## Answered

### Syntax

1. **List literals.** Lists are written `[1, 2, 3]`, with an optional trailing comma.

2. **Function types.** There is no function type syntax such as `fun(Int) -> Int`. In line with duck typing, a parameter that takes a function is a shape with a `call` method, and any value with a matching `call` method fits, including a named function:

   ```maxlang
   type IntegerTransform = { fun call(self, number: Int) -> Int }

   fun square(number: Int) -> Int {
       number * number
   }

   fun apply_twice(transform: IntegerTransform, value: Int) -> Int {
       transform(transform(value))          // calling a value calls its `call` method
   }

   apply_twice(square, 3)                   // 81
   ```

   The parser rejects `fun(...)` in a type position and suggests the shape.

3. **Operator precedence.** The familiar C order, except that `??` binds tighter than comparisons, so `age ?? 0 > 18` means `(age ?? 0) > 18`. From loosest to tightest:

   | Level | Operators | Grouping |
   | --- | --- | --- |
   | choose | `value ? a : b` | right |
   | or | `\|\|` | left |
   | and | `&&` | left |
   | comparison | `== != < <= > >=`, `is Pattern` | not chainable |
   | default | `??` | right |
   | range | `..`, `..=` | not chainable |
   | additive | `+ -` | left |
   | multiplicative | `* / %` | left |
   | unary | `-x`, `!x` | prefix |
   | postfix | calls, `.field`, `[index]`, `value?` | left |

   `a < b < c` is an error suggesting `a < b && b < c`.

4. **Statements outside functions.** There is no `main` function: the top-level statements of the entry script are the program. A failure passed up at the top level prints the error to stderr and exits with code 1. Imported files, once modules exist, may only declare things (functions, classes, types). A function named `main` is an ordinary function.

5. **Strings across lines.** A string cannot contain a raw line break. The parser rejects it and suggests `\n`.

6. **Literal patterns.** Patterns accept whole numbers, negative numbers (`-1`, `-10..0`), floats (`3.5`), strings, `true` and `false`. Range patterns need whole numbers.

7. **Mixing named and positional arguments.** Allowed, positional arguments first: `add(1, b = 2)` is fine, `add(a = 1, 2)` is an error.

8. **Fields with defaults.** Not in V1. `name: String = "x"` in a class is an error saying so.

### Ambiguities

9. **`value? {` in conditions.** In an `if` condition, a `match` subject and a `for` iterable, the first `{` opens the body, so `if parse_age(text)? { ... }` passes a failure up and then runs the body. Everywhere else `value? { }` is a presence block.

10. **Destructuring after `is` in a condition.** Not allowed: in `if user is User { ... }` the first `{` opens the body. `is` in a condition only checks the shape. Use `match` to pull fields out.

11. **Type operator grouping.** `?` binds tightest, then `&`, then `!`: `User? ! DatabaseError` is `(User?) ! DatabaseError` and `A & B ! E` is `(A & B) ! E`. A type has at most one `!`.

12. **Line continuation.** A statement continues after an open bracket or a trailing binary operator, and also when the next line starts with `.` (method chains) or `else` (after a closing `}`). A line starting with `?` or `:` does not continue `value ? a : b`; put `?` and `:` at the end of the line instead.

13. **Separators.** Match arms are separated by new lines. Shape members accept new lines or commas, so a small shape fits on one line: `{ x: Int, y: Int }`.

### Spec text

14. The Build order section said the compiler host was "not yet confirmed" while the Decisions table said it was. Fixed in the spec: Rust with inkwell, confirmed.
