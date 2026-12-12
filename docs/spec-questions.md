# Spec questions

Points the V1 spec left open or ambiguous, found while writing the compiler. Each answer below was decided by Maxime and is reflected in the compiler and the spec.

## Answered

### Syntax

1. **List literals.** Lists are written `[1, 2, 3]`, with an optional trailing comma.

2. **Function types.** Written without `fun`: `(Int) -> Int`, `(Int, String) -> Bool`, `() -> Unit`. Parameters may be named for readability: `(number: Int) -> Int`. A function type is shorthand for a shape whose only member is a `call` method, which is what a function is under the hood, so `(Int) -> Int` means `{ fun call(self, value: Int) -> Int }`. Any value with a matching `call` method fits, including a named function, and calling a value calls its `call` method:

   ```maxlang
   fun square(number: Int) -> Int {
       number * number
   }

   fun apply_twice(transform: (Int) -> Int, value: Int) -> Int {
       transform(transform(value))
   }

   apply_twice(square, 3)                   // 81
   ```

   The arrow takes everything after it as the return type: `(Int) -> Int?` returns an optional; write `((Int) -> Int)?` for an optional function. `fun(Int) -> Int` is an error suggesting the form without `fun`, and `(Int, Int)` without an arrow is an error because tuples are not in V1.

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

## Open: choices made by the type checker

The spec did not settle these. The type checker makes the choice described under each one; each is small to change.

15. **Ranges.** `1..=10` is a `List<Int>`, so it works anywhere a list does (`for`, `map`, indexing).

16. **Equality.** `==` and `!=` compare two values of the same basic type: `Int`, `Float`, `Bool`, `String` or `Unit`. Comparing class instances or lists is an error for now. `value == none` is an error suggesting `value is none`.

17. **Built-in functions.** `print(value)` takes anything with `to_string()`. `read_line() -> String?` (absent at the end of input). `read_file(path: String) -> String ! String` and `write_file(path: String, contents: String) -> Unit ! String`, with the error message as a `String`. `panic(message: String)` never returns. Built-ins cannot be passed as values.

18. **Built-in methods.** `Int`: `to_string`, `to_float`. `Float`: `to_string`, `to_int`. `Bool`: `to_string`. `String`: `to_string`, `length`, `is_empty`, `to_int() -> Int?`, `to_float() -> Float?`. `List<T>`: `length`, `is_empty`, `get(index) -> T?`, `map`, `filter`, `fold`. Classes get `with`. `map`, `filter` and `fold` are the only generic methods, built into the checker.

19. **Interpolation.** `"{value}"` needs a value with `to_string()`. Optionals and failures must be handled first.

20. **Constructors.** Arguments are passed by name only, as the spec says (`User(name = "Max", age = 30)`); a positional argument is an error showing the named form.

21. **The script.** Top-level statements are checked like the body of a function returning `Unit ! E`, where `E` is anything with `to_string()`, since the error is printed. `return` is not allowed at the top level (use `fail`). Top-level bindings are not visible inside functions: functions see only their parameters, their own bindings and top-level declarations.

22. **Optional `if` around an optional.** `if c { find_user(1) }` is a `User?`, not a `User??`: both kinds of absence are the same `none`.

23. **Narrowing.** Applies to names in `value? { }`, `value ? a : b` and `match` arms, as the spec says. `if value is Failure(message) { ... }` binds `message` in the body only when the `is` is the whole condition (not inside `&&`). There is no flow narrowing yet: after `value? { } else { return }`, `value` is still optional.

24. **Unused failures.** A statement whose value can fail, and a binding holding a `T ! E` that is never read, are errors. Parameters of type `T ! E` are exempt: they are the caller's failure.

25. **Methods as values.** Only named top-level functions can be passed as values; `numbers.map(user.greeting)` is an error.

26. **Function type parameter names.** An unnamed parameter in `(Int) -> Int` is called `value` (`value1`, `value2` when there are several), which only matters for named arguments when calling it.

27. **`match` on shapes.** A `User { .. }` pattern on a value typed by a shape (not the class itself) is allowed when `User` fits the shape, but it does not count toward exhaustiveness.

28. **Mixed classes in a list.** The spec says a `List<Named>` must hold one concrete class in V1, because of monomorphization. The type checker does not enforce this yet; code generation will.
