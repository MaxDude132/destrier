# Spec questions

Points the V1 spec left open or ambiguous, found while writing the compiler. The answers in the sections marked Answered were decided by Maxime and are reflected in the compiler and the spec. The effects section records how the compiler reads the spec where it was not explicit.

## Answered

### Syntax

1. **List literals.** Lists are written `[1, 2, 3]`, with an optional trailing comma.

2. **Function types.** Written without `fun`: `(Int) -> Int`, `(Int, String) -> Bool`, `() -> Unit`. Parameters may be named for readability: `(number: Int) -> Int`. A function type is shorthand for a shape whose only member is a `call` method, which is what a function is under the hood, so `(Int) -> Int` means `{ fun call(self, value: Int) -> Int }`. Any value with a matching `call` method fits, including a named function, and calling a value calls its `call` method:

   ```murmur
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

8. **Fields with defaults.** No longer an open question: fields and parameters can have default values since item 72.

### Ambiguities

9. **`value? {` in conditions.** In an `if` condition, a `match` subject and a `for` iterable, the first `{` opens the body, so `if parse_age(text)? { ... }` passes a failure up and then runs the body. Everywhere else `value? { }` is a presence block.

10. **Destructuring after `is` in a condition.** Not allowed: in `if user is User { ... }` the first `{` opens the body. `is` in a condition only checks the shape. Use `match` to pull fields out.

11. **Type operator grouping.** `?` binds tightest, then `&`, then `!`: `User? ! DatabaseError` is `(User?) ! DatabaseError` and `A & B ! E` is `(A & B) ! E`. A type has at most one `!`.

12. **Line continuation.** A statement continues after an open bracket or a trailing binary operator, and also when the next line starts with `.` (method chains) or `else` (after a closing `}`). A line starting with `?` or `:` does not continue `value ? a : b`; put `?` and `:` at the end of the line instead.

13. **Separators.** Match arms are separated by new lines. Shape members accept new lines or commas, so a small shape fits on one line: `{ x: Int, y: Int }`.

### Spec text

14. The Build order section said the compiler host was "not yet confirmed" while the Decisions table said it was. Fixed in the spec: Rust with inkwell, confirmed.

## Answered: type checker questions

The type checker raised these. Items marked "decided" were Maxime's choice; the others are smaller details that follow from the spec.

15. **Ranges and `for` expressions (decided).** Both are lazy generators of type `Generator<T>`: nothing runs until the generator is consumed. `1..=10` is a `Generator<Int>`, and `for n in numbers { n * n }` used as a value is a `Generator<Int>` that has not run yet. A `for` statement (its value unused) consumes its generator at once, so `for user in users { print(user.name) }` prints right away. `.to_list()` turns a generator into a `List<T>`; `map` and `filter` on a generator stay lazy, `fold` consumes it. A generator cannot be indexed, and passing one where a `List` is expected suggests `.to_list()`.

16. **Equality (decided).** `==` and `!=` are built in for two values of the same basic type (`Int`, `Float`, `Bool`, `String`, `Unit`). Any other type opts in by defining `fun equals(self, other: T) -> Bool`, which `==` calls. Lists have no `equals` in V1. `value == none` is an error suggesting `value is none`.

17. **File errors (decided).** `read_file(path: String) -> String ! FileError` and `write_file(path: String, contents: String) -> Unit ! FileError`. `FileError` is a built-in class with `path: String`, `message: String` and `to_string()`, so it can be matched on and still printed when the script fails. `read_line() -> String?` is absent at the end of input, `print(value)` takes anything with `to_string()`, and `panic(message: String)` never returns.

18. **Built-in methods.** `Int`: `to_string`, `to_float`. `Float`: `to_string`, `to_int`. `Bool`: `to_string`. `String`: `to_string`, `length`, `is_empty`, `to_int() -> Int?`, `to_float() -> Float?`. `List<T>`: `length`, `is_empty`, `get(index) -> T?`, `map`, `filter`, `fold`. `Generator<T>`: `to_list`, `map`, `filter`, `fold`. Classes get `with`. `map`, `filter` and `fold` are the only generic methods, built into the checker.

19. **Interpolation.** `"{value}"` needs a value with `to_string()`. Optionals and failures must be handled first.

20. **Constructors (decided).** Same rules as any call: positional arguments in field order, then named ones. `User("Max", 30)`, `User("Max", age = 30)` and `User(name = "Max", age = 30)` all work.

21. **The script (decided).** Top-level statements are checked like the body of a function returning `Unit ! E`, where `E` is anything with `to_string()`, since the error is printed. Top-level bindings are not visible inside functions: functions see only their parameters, their own bindings and top-level declarations. `return` is not allowed at the top level (use `fail`).

22. **Optional `if` around an optional.** `if c { find_user(1) }` is a `User?`, not a `User??`: both kinds of absence are the same `none`.

23. **Narrowing (decided).** Names are narrowed inside `value? { }`, `value ? a : b` and `match` arms, and also after a branch that always exits: after `if user is none { return 0 }`, `if age is Failure(message) { fail ... }` or `user? { ... } else { fail ... }`, the name keeps its narrowed type for the rest of the block. `if value is Failure(message) { ... }` binds `message` only when the `is` is the whole condition (not inside `&&`).

24. **Unused failures.** A statement whose value can fail, and a binding holding a `T ! E` that is never read, are errors. Parameters of type `T ! E` are exempt: they are the caller's failure.

25. **Methods as values (decided).** A method taken from a value is bound to it: `max.greeting` is a `() -> String` that remembers `max`, and `["a", "b"].map(max.greet)` works. This is the one kind of closure in V1. A static method taken from its class (`User.guest`) is a plain function. An instance method taken from the class (`User.greeting`) is an error suggesting a bound method.

26. **Function type parameter names.** An unnamed parameter in `(Int) -> Int` is called `value` (`value1`, `value2` when there are several), which only matters for named arguments when calling it.

27. **`match` on shapes.** A `User { .. }` pattern on a value typed by a shape (not the class itself) is allowed when `User` fits the shape, but it does not count toward exhaustiveness.

28. **Mixed classes in a list (decided, then changed).** At first a list literal mixing classes (`[user, dog]`) was a type error until runtime dispatch. Changed by Maxime on 2026-12-12: lists may mix classes, now that runtime dispatch is in (item 52).

## Answered: code generation questions

Code generation (build step 3) needed these. All were decided by Maxime on 2026-12-12.

29. **`return`, `fail` and `?` inside a lazy `for` expression (decided).** They are type errors. The body of `values = for n in numbers { ... }` runs later, when the generator is consumed, possibly after the function has returned, so leaving the function from it has no meaning. The error suggests a `for` statement, where they work because the loop runs at once, or handling absence and failure inside the body with `??`.

30. **How values print (decided).** `print` adds a line break. `Int` prints in decimal, `Bool` as `true` or `false`. A `Float` prints as the shortest text that reads back as the same number, always with a decimal point or an exponent so it still looks like a `Float`: `3.0`, `0.1`, `0.30000000000000004`, `1.5e+21`.

31. **How the program stops (decided).** A failure passed up at the top level prints `error: ` and the error's `to_string()` on standard error, and exits with code 1. A panic (`panic(message)`, stack overflow) prints `panic: ` and the message on standard error and exits with code 101, like Rust.

32. **Arithmetic limits (decided).** `Int` has no limits: it grows as big as it needs to, so `9223372036854775807 + 1` is `9223372036854775808` (decided by Maxime on 2026-12-12, item 59; it used to panic). Dividing an `Int` by zero is a `DivisionByZero` failure (item 59). `MIN % -1` is 0. `Float` division by zero follows IEEE (infinity or NaN). `Float.to_int()` truncates toward zero and is exact for every finite `Float`; it gives `Int ! FloatError`, failing for infinity and NaN (decided by Maxime on 2026-12-12; it used to give 0). The built-in class `FloatError { value: Float }` prints as `infinity has no Int value`, `negative infinity has no Int value` or `NaN has no Int value`. A float literal still needs `?` or `??`, unlike a nonzero literal divisor. `%` keeps the sign of the left side, as in C and Rust (`-7 % 3` is `-1`).

33. **Text details (decided).** `String.length()` counts characters (Unicode code points), not bytes. `<` on strings compares code point by code point. `to_int()` accepts an optional sign and digits only, with no spaces; `to_float()` accepts what C's `strtod` reads, without leading spaces. `read_line()` removes the line break (`\n` or `\r\n`) and is `none` at the end of input.

34. **`FileError.to_string()` (decided)** gives `path: message`, where the message is the operating system's text, such as `notes.txt: No such file or directory`.

35. **Values that cannot have one concrete class (decided, now lifted).** Code generation used to report an error when one value could hold different classes. Runtime dispatch (item 52) removes that limit.

## Effects and the dependency graph

Build step 4 (effect inference and the dependency graph) needed these. None of these change a program's output; they decide what may run at the same time. Items 36 to 43 were decided by Maxime on 2026-12-12.

36. **Which code a call reaches (decided).** Effects are inferred per copy of a function, like the copies code generation makes for each set of argument classes, so a method call runs exactly the method of the value's class: `label(quiet)` is pure when `Quiet.describe` is, even if another class's `describe` prints. Inside a function, a method called on a parameter shows as `effects of <thing>.describe`, filled in by each caller. Only when a value's class cannot be followed at all does a call get the effects of every class's method of that name that fits the value's type.

37. **Functions as values (decided).** Calling a parameter that holds a function (or a generator, or an object with `call`) does whatever the argument does, filled in at each call site: `twice(shout, "b")` acts on the console and `twice(quiet, "a")` is pure. Functions stored in object fields and in lists are followed too: `Button("loud", shout).click()` acts on the console and `Button("silent", quiet).click()` is pure, and calling an element of `[quiet, shout]` may act on the console. Only a function whose origin cannot be followed (for example one returned from a function after the analysis gave up following returned values) is assumed to act on any target.

38. **Effects the language calls for you (decided).** `print` and `"{value}"` call `to_string`, `==` and `!=` call `equals`, and an `if` condition or `match` guard calls `to_bool`. These methods may have effects, and their effects count like any call.

39. **Lazy generators (decided).** A `for` expression, and `map` and `filter` on a generator, do nothing when they run: their body's effects happen where the generator is consumed (a `for` statement, `fold`, `to_list`). A function that returns a generator is pure; consuming what it returned has the body's effects. A generator can be consumed only once: any use of a generator binding (consuming it, wrapping it with `map` or `filter`, passing it on) uses it up, so using it again is a type error, and so is using one bound outside a loop inside the loop's body. Using it in two branches of an `if` or `match` is fine, since only one runs. The error suggests calling `.to_list()` once and reusing the list.

40. **File paths (decided).** A path written as a literal is compared after normalizing it as text: `./out/../a.txt` and `a.txt` are the same file, and two different relative paths are different files, since the working directory cannot change during a run. A relative and an absolute path may be the same file, so they are resolved to full paths and compared when the program runs. A path computed at run time is compared at run time too; until then the effect waits for every earlier effect on a file it might share. Symbolic links are not followed, as the spec allows.

41. **Reads (decided).** Reads of the same file may run at the same time. A write waits for every earlier read and write of its file, and a read waits for the last write before it. `mur graph` marks reads with `(read)`.

42. **Branches (decided: only the branch that runs).** An `if`, `match` or presence block is one statement for the graph of its block, and its effects are those of every branch. A target that only some branches act on (not the condition, the subject or a guard, which run before a branch is chosen) gives later statements a `maybe` edge, and never ends their search for earlier effects on that target. At run time the edge is released as soon as the statement picks a branch that cannot act on the target, so `if verbose { print("...") } else { ... }` holds back the next `print` only when it prints. A missing `else` counts as a branch acting on nothing, but releases nothing early. Inside each branch the same rules apply again.

43. **Early exit and earlier effects (decided).** When a function leaves early (`?`, `return`, `fail`, `panic`), only the effects written after the exit in source order are cancelled if they have not started. Effects written before it always run, `panic` included, so a `print` before a failing line always appears. Effects written after it on other targets may already have started (item 44).

## The parallel runtime

Build step 5 (the thread pool) needed these.

44. **Effects after a line that may fail (decided).** Effects do not wait for earlier statements that may leave early: `write_file("a.txt", a)?` followed by `print("done")` may print before the write fails. When nothing fails, the output is exactly that of running the statements in order; when something fails, effects on other targets written after the failing line may or may not have happened, as the spec's Guarantees section says. The other choice, making every effect wait for each earlier statement that may leave, would make output identical in every case but would run file operations written with `?` one at a time. Decided by Maxime on 2026-12-12: keep the spec.

45. **Which exit wins.** When several statements of a block leave early at the same time, the one written first wins, and what the others return is discarded. A panic counts as leaving at its statement: if an earlier statement fails normally, the function returns that failure and the later panic is dropped, as it would never have happened when running in order. (How the compiler reads the spec; it keeps output closest to running in order.)

46. **What runs as a task (how the compiler reads "can run as soon as ready is a permission").** A block runs on the pool when one of its statements does real work (calls a function of the program or a function value, runs a loop, or reads or writes a file) and does not depend, directly or not, on every other statement of the block. Then every statement of the block is a task, except the value of a function's last statement, which runs in the function after the others so that a tail call stays a tail call. Blocks whose runs take less than about 20 microseconds stop using the pool after a few runs, and a block runs in order whenever the pool has more queued tasks than threads. None of this changes what a program prints.

47. **Not done yet in V1 (gaps, not choices).**
    - Loop iterations: done for pure work (item 49). Bodies whose effects act on different targets in different iterations (one file per item) still run those effects one iteration after the other.
    - A `maybe` edge between two file effects is released at run time once both paths are known and differ (item 50). A `maybe` edge for anything else known only at run time (a function passed as an argument, a path computed inside an expression such as `"{dir}/a.txt"`) is kept: the later statement waits even when the two targets turn out to differ.
    - Drop after last use is done for bindings (item 51). Every count is still atomic (measured to cost little, see benchmarks/), and only `List.append` (item 76) and `with`/`without` on maps and sets (item 105) reuse a value in place when unique.
    - `MURMUR_THREADS` sets the number of threads and `MURMUR_STATS` prints what ran in parallel. They are for testing and tuning, not part of the language.

48. **Nothing runs ahead of an early exit when it could recurse (decided).** Decided by Maxime on 2026-12-12: always wait, the safe rule. Recursion is how Murmur loops, and its base case is often an early exit: `if n == 0 { return 0 }` then `rest = count(n - 1)`. Starting `count(n - 1)` before the `if` has decided would recurse forever, so a statement that may call a recursive function (directly, through other functions, or through a function value that might be one) waits for every earlier statement of its block that may leave the function. Other work after an exit still starts early (item 44). For the same reason, a loop whose body may leave the function takes its items one at a time and never computes items ahead (item 49).

49. **Loop iterations on the pool (how the compiler reads the spec).** Iterations share no bindings (nothing is mutable), so only effects tie them together. The compiler uses that in three places:
    - `map` and `filter` with a function that acts on no target, and `for` expressions whose body acts on no target, compute many items at once: a whole list in chunks, or a generator a window of items ahead of whoever consumes it. A panic in one item is raised when the consumer reaches that item, so whatever the program did with the items before it still happens first.
    - A `for` statement whose body starts with bindings that act on no target and do real work, such as `value = fibonacci(n)` before `print(value)`, runs those bindings for items ahead of the loop, on the pool, and the rest of the body item after item, in order. Only loops whose body never leaves the function are split this way (item 48).
    - `fold` stays in order: each step needs the previous total. Folding a mapped list or generator still gets the mapped part in parallel.

    In every case the output is exactly that of a one-thread run, panics included; only the speed changes. With an effectful function (`print` inside the mapped function), items are computed one by one, in order, when consumed.

50. **File paths compared at run time (how the compiler reads items 40 and 42).** When a statement waits for an earlier one only because their files may be the same (`write_file(first, a)` then `write_file(second, b)` with paths computed at run time), and every such path is a literal, a parameter or a binding (not an expression), the block gets a small extra task that compares the paths as soon as they are known. If they name different files, the later statement stops waiting. Paths are compared after making them absolute against the working directory and removing `.`, `..` and repeated slashes, without following symbolic links (two paths reaching one file through a link count as different files, as the spec allows in V1). A path built inside the call, such as `write_file("{dir}/a.txt", text)`, is not compared: bind it to a name first.

51. **Drop after last use (how the compiler reads the spec's Memory section).** A binding's value is released right after the last statement of its block that reads it, rather than when the block ends. In a block run on the thread pool, a small extra task releases it once every statement reading it has finished. The unit is the statement: a value read in the middle of a long statement lives until that statement ends. Values the compiler makes for itself (a loop's source, a function's arguments) still live until their scope ends. Nothing a program prints changes; `MURMUR_STATS` reports the most objects alive at once (`peak objects`) to test it.

52. **Values of several classes (runtime dispatch, decided).** Decided by Maxime on 2026-12-12: the type is inferred, with no annotation needed. When the branches of an `if`, `match`, `??` or presence block, or the items of a list, are different classes, the value's type is the shape they share: the fields both have (with types that fit one another) and the methods both have with the same parameters. `if flag { user } else { dog }` has type `{ name: String }` when both have a `name`. Such a value can be passed to functions, its fields read and its methods called, and `match` can test its class (`User { age, .. } => ...`). Values of one class keep compiling to one copy of the code per class, as before; only values that really can be of several classes pay for a lookup in a small table. Not supported yet: `==` and implicit `to_string` on them (unless the shape has a `to_string` method), using one of their methods as a function value, and joining lists of different classes (`if flag { users } else { dogs }`).

## Language features after V1

53. **Exposed fields (`expose`, decided).** `expose owner: User` in a class makes the members of `owner` members of the class: `account.greeting()` runs `account.owner.greeting()`, and `Account` fits every shape its own and exposed members make up. Decided by Maxime on 2026-12-12:
    - Exposure chains: when `User` exposes `address`, a class exposing a `User` also gets `city`.
    - `equals`, `to_string` and `to_bool` pass through like any other method, so `print(account)` prints the owner and two accounts with equal owners are `==` unless `Account` defines its own.
    - `with` and patterns reach exposed fields: `account.with(name = "Bo")` copies the owner with the new name (`account.with(owner = account.owner.with(name = "Bo"))`), and `Account { name, .. }` reads `account.owner.name`.

    How the compiler reads the rest:
    - `expose` is not a reserved word: it marks a field only when another name follows it, so a field or binding may still be called `expose`.
    - Only a field whose type is a class or a shape can be exposed. An optional or fallible field is an error, since the members would not always be there.
    - The class's own fields and methods win over exposed ones. Two exposed fields offering the same member the class does not define is an error at the class, as the spec says; it names both fields.
    - Exposed fields may not lead back to their own class (`A` exposes `B`, which exposes `A`): an error, since looking members up would never end.
    - The constructor takes the exposed field itself (`Account(owner = user, balance = 0)`), not its members.
    - `with` and patterns reach fields through exposed fields whose type is a class. A field reached through an exposed field typed as a shape cannot be changed by `with` or read by a pattern, since the class behind it is not known; reading it and calling methods on it work.
    - One `with` may not change an exposed field and a member reached through it (`with(owner = u, name = "B")`): the field would change twice.
    - A pattern without `..` must list the class's own fields only, not exposed ones.

54. **Enums (decided).** Decided by Maxime on 2026-12-12:
    - Variants are classes: `enum Shape { Circle { radius: Float }, Square { side: Float }, Empty }`. Each variant is built and matched like a class.
    - Variant names are scoped to their enum: `Shape.Circle(radius = 1.0)` and `Shape.Circle { radius } => ...`, so two enums may both have an `Empty`.
    - A `fun` in the enum body belongs to the enum: its `self` is a `Shape`, and it usually matches on `self`. Variants may define their own methods.

    How the compiler reads the rest:
    - `enum` is not a reserved word: it starts a declaration only when a name follows it.
    - Variants are separated by new lines or commas, and so are the fields of a variant (`Save { path: String, text: String }`), unlike a class body, where each member takes its own line.
    - A variant without fields is written without parentheses: `Shape.Empty` makes one, and the pattern `Shape.Empty` matches it. Any variant name alone is a pattern matching every value of that variant (`Shape.Circle` is `Shape.Circle { .. }`).
    - Making a variant gives a value of the variant's own type, `Shape.Circle`, which can be used as a type and fits `Shape`. Where two different variants meet (branches of an `if`, items of a list), the type is `Shape`.
    - Enums are closed: only their variants fit `Shape`, even if another class has the same fields.
    - A value of type `Shape` has the fields and methods every variant has (as for values of several classes, item 52), plus the enum's methods. A value known to be a `Shape.Circle` also has the enum's methods (told Maxime; he can reverse it).
    - A variant may not define a method its enum defines.
    - A `fun` in the enum body without `self` is a function of the enum: `Shape.unit()`. Enum methods are also function values taking the value first: `shapes.map(Shape.area)`.
    - A `match` on a `Shape` is complete when every variant is covered; the error names the missing ones.
    - `Shape.Triangle` with no such variant or function is an error at the name.
    - In a copy of a function compiled for one variant, the arms for other variants are left out (this also fixes the same case for values of several classes).

55. **Generic functions and classes (decided).** Decided by Maxime on 2026-12-12: type parameters are declared explicitly, `fun first<T>(items: List<T>) -> T?` and `class Box<T> { value: T }`, with bounds written as shapes, `<T: Named>`. A single letter such as `T` is allowed as a type parameter name, an exception to the no-abbreviations rule; full names work too.

    How the compiler reads the rest:
    - Calls never write type arguments: `first([1, 2])` and `Box(1)` work them out from the arguments (or fields). A parameter met twice takes the common type of both values. One left unknown, such as the `T` of an empty list, becomes `Never`, as for `[]`.
    - Types do write them: `Box<Int>`, `Pair<String, Int>`. `Box` alone as a type is an error naming the parameters. Inside its own class, `Box<T>` is the class itself.
    - Inside a generic function or class, an unbounded `T` has no members: it cannot be printed, compared with `==` or have fields read, and only a `T` fits a `T`. A bound gives it the bound's members: with `<T: Named>`, `thing.name` works. A type argument that does not fit the bound is an error at the call, constructor or type that gives it.
    - A type parameter may not reuse the name of a type (`fun f<Int>` is an error), nor be declared twice in one list.
    - A field typed by a bounded type parameter may be exposed (`expose value: T` with `T: Named`): inside the class it offers the bound's members, and a `Labeled<User>` offers all of `User`'s.
    - Patterns name the class without type arguments: `Box { value }` matches a `Box<Int>`.
    - Code generation makes one copy of a generic function per set of concrete types it is called with, and one copy of a generic class per set of type arguments, as for the rest of V1 (monomorphization). `Box<Int>` and `Box<String>` are different classes at run time; both fit a shape their members fit.
    - Not yet: type arguments written at a call (`first<Int>([])`), and a bound saying "can be compared with `==`" that basic types also fit. A bound for printing already works: `<T: { fun to_string(self) -> String }>` accepts `Int` and `String` as well as classes with `to_string`.
    - Found while building this: a recursive method on a recursive class (`next.total()` inside `Node`) made the effect analysis loop forever. It now stops when a call reaches a copy it is already applying.

56. **Generic enums.** `enum Tree<T> { Leaf { value: T }, Branch { left: Tree<T>, right: Tree<T> }, Empty }` follows the generics rules of item 55 (decided there):
    - The enum's type parameters belong to every variant and every method: `Tree.Leaf(1)` is a `Tree.Leaf<Int>`, which is a `Tree<Int>`. Enum methods see `T` and may return it (`fun first(self) -> T?`).
    - A variant whose fields do not mention a parameter leaves it unknown: `Tree.Empty` is a `Tree<Never>`, which fits every `Tree<...>`, so `nothing: Tree<Int> = Tree.Empty` works and `[Maybe.Just(1), Maybe.Nothing]` is a `List<Maybe<Int>>`. Generic enums are covariant in this way (values never change, so this is safe); generic classes already fit structurally.
    - `match` on a `Tree<Int>` names the variants without type arguments, and must cover them all, as for other enums.
    - At run time a value of type `Tree<Int>` remembers its type arguments, so the enum's methods and patterns know what `T` is. `Tree<Int>` and `Tree<String>` values do not share compiled code.
    - Inside a generic function or class, a method of `Tree<T>` called on a `Tree<T>` gives back a `T` (the code's own type parameters stand for themselves).

57. **Local functions and closures (decided).** Decided by Maxime on 2026-12-12, after seeing arrow lambdas (`(n) => n * 2`), anonymous `fun(n: Int) { ... }`, Kotlin-style `{ n -> ... }`, a trailing block `map { number in ... }`, an `it` placeholder and `_` gaps: none of the anonymous forms for now. Instead a `fun` may be declared inside a function body. It is used by name, called or passed as a value, and it reads the bindings around it (a closure):

    ```
    fun scale(numbers: List<Int>, factor: Int) -> List<Int> {
        fun times_factor(number: Int) -> Int { number * factor }
        numbers.map(times_factor)
    }
    ```

    How the compiler reads the rest:
    - A local function sees the parameters and bindings declared above it in the enclosing blocks, the local functions declared above it, itself (it may be recursive), and `self` in a method. It cannot be used above its declaration.
    - Its name and its parameters follow the no-rebinding rule: a parameter may not reuse a name in scope around it.
    - Values never change, so a closure captures values, not variables; it may outlive the function that made it (`fun make_greeter(...) -> (String) -> String` returning a local function works).
    - A function declared inside a local function cannot call that local function (it is not finished there); two local functions side by side can call the earlier one.
    - Local functions may be generic and may use the type parameters of the function around them.
    - Only functions can be declared inside a body; classes, types and enums stay at the top level.
    - The compiler moves each local function to the top level, with what it captures as extra leading parameters (`scale.times_factor(factor, number)`). A direct call passes them straight in; using the name as a value makes a closure holding them. Effects are inferred as for any function, so a local function that writes a file the caller named orders by that file.
    - Found while building this: a `for` loop ending a function that returns `Unit` was treated as a lazy generator by the effect analysis, so its effects could be reordered with the caller's. It is now a statement that runs at once, as code generation already did.

58. **Atomic effect groups (decided).** Decided by Maxime on 2026-12-12: all or nothing (rejected: checking everything first and then acting, and undo steps written by the user). `atomic { ... }` runs its block so that the effects inside happen together or not at all:

    ```
    fun save_pair(first: String, second: String) -> Unit ! FileError {
        atomic {
            write_file("one.txt", first)?
            write_file("two.txt", second)?
            print("saved both")
        }
    }
    ```

    How the compiler reads the rest:
    - File writes inside the block go to a temporary file next to the target (`one.txt.murmur-<process>-<number>`), and text printed inside is held. When the block finishes normally, each written file is moved into place (a rename, which is atomic per file) and then the held text is printed, in order. A read inside the block of a file it wrote sees the staged contents.
    - The block is cancelled, and nothing inside it happens, when a `?` or `fail` inside it leaves the function, when the block's own value is a failure (`outcome = atomic { ...; write_file(a, b) }` with a failing last write), or when the program panics or stops on a failure. Temporary files are removed then, and at exit.
    - `return` inside an atomic block is a checker error (the block would stop halfway); return after the block, or use `fail` to cancel it.
    - `atomic` is a word only when a `{` follows it, so `atomic` stays usable as a name.
    - Atomic blocks nest: an inner block that succeeds joins the outer one (its effects happen when the outer block ends); an inner block that is cancelled drops only its own effects.
    - What runs inside a block runs on one thread, in order; the block as a whole still runs in parallel with lines on other targets, ordered as usual with lines on the same targets (the graph shows it as one line with an `atomic:` body).
    - The block covers what it does while it runs, including inside the functions it calls. A function value made inside and called later is not covered.
    - Not covered: reading from the console, and anything outside the program. If moving one of several files into place fails at the end (for example the disk filled up), the program panics, since the files already moved cannot be put back; within one file system this does not happen in practice.

59. **Panics reviewed (in progress).** Maxime asked on 2026-12-12 whether panics are a good idea. Panics stay uncatchable and mean "this is a bug". Before the review a program could panic on `Int` overflow, `Int` division or remainder by zero, `list[i]` out of range, `panic(message)`, running out of memory, and an atomic block that cannot move a file into place.
    - **Getting an item from a list (decided).** Decided by Maxime: getting an item from a container gives the item or a failure. `list[i]` is a `T ! IndexError`; the built-in class `IndexError { index: Int, length: Int }` prints as `index 5 is out of bounds for a list of length 2`. Write `items[0]?`, `items[0] ?? fallback` or `match` on it. A negative index fails the same way. `list.get(i)` still gives `T?`, for when the reason does not matter.
    - **Stack overflow (bug fix).** Recursion deeper than the stack used to kill the program with a signal and lose output still buffered. It is now a panic like the others: `panic: stack overflow`, exit code 101, earlier prints kept.
    - **`Int` overflow (decided).** First decided as wrap-around, then changed by Maxime the same day: an `Int` can never wrap around; it expands its size automatically. Rejected: a panic with `checked_add`-style methods, and making every operator fallible.
      - Representation: one 64-bit word. With the lowest bit set it holds a small integer in its upper 63 bits; otherwise it points to a counted big integer in the runtime (32-bit limbs, sign and magnitude). A big integer is always outside the small range, so each number has one form and small words compare directly.
      - Generated code does small `+`, `-`, `*`, comparisons and `==` itself with one tag test and an overflow check, and calls the runtime for big operands or results; `/` and `%` always call the runtime. Truncating division and a remainder with the sign of the left side, as before.
      - Literals of any length work (`123456789012345678901234567890`). Patterns still take literals that fit in 64 bits.
      - `list[i]` with an index too big for a word is an `IndexError`; lengths are small. Ranges step through big numbers too.
      - Cost: tight integer code runs about 1.4 times slower than plain 64-bit math (`fibonacci(32)` plus a 20-million-item fold: 0.12 s before, 0.17 s after).
    - **Division by zero (decided).** Decided by Maxime (over a panic with a `checked_divide` method, or giving 0): `Int` `/` and `%` give `Int ! DivisionByZero`, so `(total / count)?` or `total / count ?? 0`. The built-in class `DivisionByZero { dividend: Int }` prints as `division by zero`. A divisor written as a literal other than zero (`n / 2`, `n % -3`) cannot fail, so the result stays a plain `Int` (the compiler's reading, to keep halving and parity checks short). `Float` division still follows IEEE (infinity or NaN).
    - What still panics: `panic(message)`, running out of memory, recursion deeper than the stack, and an atomic block that cannot move a file into place.

60. **Implicit `self` (decided).** Asked for by Maxime on 2026-12-12; each choice below is his.
    - `self` is never written as a parameter: `fun greeting() -> String { "Hi {self.name}" }`. Writing `fun greeting(self)` is a parser error whose help says to drop it (a clean break; every test and example was updated).
    - Inside a method, fields and other methods are always reached through `self` (`self.name`, `self.greeting()`); a bare name is always a binding or a parameter.
    - Whether a class function is a method is inferred from its body: if `self` appears anywhere in it (local functions included), it is a method. If not, it can be called on the class (`Counter.zero()`). Rejected: a `static` keyword and a separate block.
    - The compiler's reading: a function that does not use `self` can also be called on a value (`counter.zero()`, the value is evaluated and dropped) and counts as a method for shapes, so `class Square { fun corners() -> Int { 4 } }` still fits `{ fun corners() -> Int }`. Without this, a method returning a constant would stop fitting its shape.
    - Shape members never write `self` either: `type Named = { name: String, fun greeting() -> String }`. Signatures in messages and in `mur check` are shown without `self`.
    - Enums follow the same rule for their own functions: one that uses `self` is an enum method (`shape.area()`); one that does not is called on the enum (`Shape.unit()`). Unlike class functions, an enum function without `self` cannot be called on a value yet.

61. **Modules and imports (decided).** Asked for in the tooling stage, 2026-12-12; each choice below is Maxime's.
    - Imports name what they bring in, like Python's from-import: `from geometry.shapes import Circle, area`. There is no whole-module import (`import geometry.shapes`, then `shapes.area`). Rejected: qualified access only, and both forms.
    - Everything at the top level of a file (function, class, enum, type) can be imported unless it is declared `private`: `private fun helper()`. Rejected: everything public with no keyword, and an `export` keyword.
    - Module paths are found from the folder of the entry script (the file given to `mur`): `geometry.shapes` is `geometry/shapes.mur` there, whichever file imports it. A leading dot makes the path relative to the importing file, as in Python: `from .numbers import double` is next to it, and each further dot goes one folder up. Going above the entry script's folder is an error.

    How the compiler reads the rest:
    - `from`, `import` and `private` are not reserved words. `from` starts an import only at the top level of a file; a newline may follow each comma of the imported names.
    - Imported files may only declare things: a statement at the top level of one is an error (only the entry script runs). The entry script itself cannot be imported.
    - Imports may form cycles, since files only declare things. Each file is read once however often it is imported.
    - An imported name may not clash with a declaration of the same file or with a different import of the same name (importing the same declaration twice is allowed). A local binding or parameter may reuse an imported name, as with any top-level name.
    - An enum's variants and functions come with the enum: `from shapes import Shape`, then `Shape.Circle(...)`. Variant classes cannot be imported on their own.
    - The loader merges every file into one program and renames each declaration of an imported file to its full name (`geometry.shapes.Circle`); messages, `mur check` and `mur graph` show those names. The entry script's names stay as written.
    - `mur parse` and `mur tokens` look at the one file given; the other commands load its imports too. Errors point into whichever file they are in.

62. **Formatter (decided).** Decided by Maxime on 2026-12-12: one fixed style with no options, like gofmt (rejected: a few options in a `murmur.toml`). `mur format [--check] <files or folders>`.

    How the formatter reads the rest:
    - Four spaces, 100 columns. Argument, parameter and list brackets that do not fit put one item per line with a trailing comma. A long `a + b + c` breaks after each operator; a chain of two or more method calls breaks before each `.call()`. A lone `match`, `if` or `for` argument hugs the parentheses: `print(match x {` ... `})`.
    - A block, class, enum or shape body written on one line stays on one line if it holds a single statement or member (an enum without fields or methods may hold several, `enum Light { Red, Green }`) and fits; otherwise every statement or member goes on its own line, as do `match` arms. When an `if ... else` spans several lines, each of its blocks does. Class fields are never put on one line together, since a class body has no commas.
    - Blank lines are kept, at most one in a row; none are added. Declarations are not reordered.
    - Comments are kept: on their own line, after code (lined up with the comments of neighbouring lines, as gofmt does), or after an opening `{`. A comment inside an expression moves to its own line before the statement.
    - Parentheses are written only where precedence needs them, with two exceptions for the reader: arithmetic inside a range (`(n - 1)..n`), and an `if`, `match` or `for` used as the condition, subject or iterable of another one. `-(-x)` keeps its parentheses. `x ?? fail "..."` needs none.
    - Number literals keep their spelling; strings without interpolation are kept as written, others are re-escaped.

63. **Language server (decided).** Decided by Maxime on 2026-12-12: the server (`mur lsp`) plus a small VS Code extension in the repository (`editors/vscode`: syntax colors, starts the server), with setup notes for other editors in the README (rejected: the server only, and packages for several editors).

    How the server reads the rest:
    - It offers errors as you type, formatting, hover, go to definition and a document outline. Completion, rename and find references are left for later.
    - Each change re-checks the edited file as an entry script, with its imports, using the text of files open in the editor. Module paths are found from the workspace folder when the file is in it, else from the file's folder. A file below the workspace folder is checked under its module name (`geometry.shapes`), so its relative imports resolve and a file importing it back is not an error; its declarations show under their full names, as in messages.
    - Errors in an imported file are published on that file. An error in the entry script's top-level statements cannot come from an imported file, since imported files are checked as entries only when opened.
    - Hover shows the inferred type of a binding (on its name) or of the innermost expression; on a declaration's name, its signature as written.
    - Go to definition finds a top-level declaration in any file, the nearest earlier local binding, parameter, `for` variable or pattern binding in the same declaration, and a field or method of the class of the object before the dot. It does not follow shapes or enums yet.
    - A compiler panic while checking is caught: the server stays up and that change publishes nothing.
    - Added 2026-12-14 (after the `database` blocks, default values and migrations): the server checks a file the way `mur check` does, so code the compiler writes for databases, default values, JSON and references is checked too, and the one-database rule for `atomic` is reported. An error inside such written code, which no editor can open, is shown at the top of the edited file. Hover on a table's name (in the declaration or in `User.filter(...)`) shows `table User`; on a column, or on `User.age` and `order.user`, the column as declared; go to definition goes to the table or column (`order.user_id` goes to the reference column `user`). The outline lists each database's tables with their columns, views and triggers, and each migration file's created tables, views and triggers.
    - A migration file (`migrations/Shop/0002_x.mur`) is checked with the file beside the `migrations` folder that declares `database Shop`, with every migration's `data` block checked as `mur migrate` would; errors in it, and in the declaring file, are published on both. Inside a `data` block, a table's name goes to the step that created it. A migration file not saved yet is not part of the program (the loader lists the folder on disk), so it gets no hover or definition until it is saved.

64. **Library methods of built-in types (decided in part).** Decided by Maxime on 2026-12-12: the standard library is built in six steps (these methods; `Map` and `Set`; files and paths; time and random; JSON; HTTP), and methods on built-in types are part of the compiler, always available without an import. Topic libraries will be modules imported by plain name (`from json import parse`, no `std.` prefix).

    The methods, and how the compiler reads the rest:
    - `String`: `contains(part)`, `starts_with(prefix)`, `ends_with(suffix)`, `index_of(part) -> Int?`, `split(separator) -> List<String>`, `lines()`, `characters()`, `trim()`, `trim_start()`, `trim_end()`, `uppercase()`, `lowercase()`, `replace(old, new)`, `repeat(times)`, `slice(start, end)`.
    - `List<T>`: `first() -> T?`, `last() -> T?`, `append(item)`, `append_all(items)`, `reversed()`, `slice(start, end)`, `take(count)`, `skip(count)`, `find(test) -> T?`, `any(test)`, `all(test)`, `count(test) -> Int`, `sorted_by(key)`. Only for some items: `contains(item)` and `index_of(item) -> Int?` need items `==` works on (basic types, or a class with `equals`); `sorted()`, `minimum() -> T?` and `maximum() -> T?` need `Int`, `Float` or `String` items; `join(separator)` needs `String` items; `sum()` needs `Int` or `Float` items. Using one on other items is a type error that names what is needed.
    - `Int`: `absolute()`, `minimum(other)`, `maximum(other)`. `Float`: `absolute()`, `square_root()`, `floor()`, `ceiling()`, `round()` (half away from zero; all give a `Float`, `to_int()` converts), `power(exponent)`, `minimum(other)`, `maximum(other)`.
    - Names follow Kotlin where it has one, without abbreviations: `sorted`/`reversed` give new lists (nothing is changed in place anyway), `square_root` not `sqrt`.
    - Positions count characters (code points), as `length` does. `slice`, `take` and `skip` clamp their bounds to the string or list instead of failing: `"abc".slice(1, 99)` is `"bc"`, and an end before the start gives an empty result. `list[i]` stays the way to say an index must exist.
    - `split("")` splits into characters. `lines()` splits at `\n`, drops a `\r` before it, and a final line break does not start an empty last line. `trim` removes ASCII white space.
    - `uppercase` and `lowercase` map Latin (including accented letters and Latin Extended-A), Greek and Cyrillic letters one to one; other characters are kept (no `ß` to `SS`).
    - `sorted` and `sorted_by` are stable; `sorted_by` calls its key once per item. `minimum` and `maximum` give the first of equal items. NaN sorts as equal to everything.
    - `find`, `any`, `all`, `count` and `sorted_by` take a function like `map` does, run it on the items in order, and stop early where they can (`find`, `any`, `all`). Their function's effects count as the call's effects; `contains` and `index_of` count the effects of `equals`.
    - Not added yet: `Int.power` (a negative exponent has no `Int` answer), list `+`, tuples (`zip`, `enumerate`), and methods on generators other than `map`, `filter`, `fold` and `to_list`.

65. **Maps, sets and pairs (decided in part).** Decided by Maxime on 2026-12-12: maps are built by passing their entries to the constructor, `Map(key -> value, ...)`, and sets the same way, `Set(item, ...)` (first written `Map.of(...)`, then the `of` dropped the same day) (rejected: a Swift-style literal `["a": 1]` and a brace literal `{"a": 1}`), and `a -> b` is a general pair, usable anywhere (rejected: Kotlin's `a to b`, `a => b`, `(a, b)` and `a: b`).

    ```murmur
    ages = Map("Ada" -> 36, "Max" -> 12)
    print(ages["Ada"]!)              // Int ! KeyError
    print(ages.get("Bob") ?? 0)      // Int?
    older = ages.with("Max", 13)
    colors = Set("red", "green")
    ```

    How the compiler reads the rest:
    - `Pair<A, B>` is a built-in generic class with fields `first` and `second`, declared in Murmur and added to every program; `Pair("a", 1)` also builds one, and declaring another `Pair` is an error. `a -> b` binds looser than `??` and arithmetic and tighter than comparisons, so `"a" -> 1 + 2` is `"a" -> 3`; it does not chain (`a -> b -> c` is an error; parenthesize).
    - `map[key]` gives `V ! KeyError`, following list indexing (item 59's rule: getting an item from a container gives the item or a failure). `KeyError` is a built-in class with the key's text in `key`; its `to_string` is `key not found: <key>`. `map.get(key)` gives `V?`.
    - Map keys and set items must be `Int`, `Float`, `String` or `Bool`, checked where the type is written or worked out. Maps and sets are ordered by key: `keys()`, `values()`, `entries()` and `to_list()` come out sorted, so output never depends on insertion order or hashing.
    - `Map<K, V>`: `length`, `is_empty`, `get`, `contains_key`, `with(key, value)`, `without(key)`, `with_all(other)` (the other map's values win), `keys`, `values`, `entries` (a `List<Pair<K, V>>`). `Set<T>`: `length`, `is_empty`, `contains`, `with`, `without`, `union`, `intersection`, `difference`, `to_list`. Lists gain `to_set()` (key items) and `to_map()` (a list of pairs; a later pair with the same key wins, as in `Map`).
    - `Map()` and `Set()` with nothing in them need a written type, like `[]`: `scores: Map<String, Int> = Map()`.
    - Maps and sets are persistent balanced trees: `with` and `without` copy one path (log n nodes) and share the rest, so building a map one entry at a time is not quadratic.
    - Not yet: `for` directly over a map or set (use `entries()` or `to_list()`), `==` on maps, sets and lists, printing them directly, and map keys of other types (a class would need an ordering).

66. **Files and paths (decided in part).** Decided by Maxime on 2026-12-12: every file function lives in a `files` module, including `read_file` and `write_file`, which stop being global (existing programs add `from files import read_file`); the new ones are `append_file`, `delete_file`, `file_exists`, `list_folder` and `create_folder`. Path helpers are in a `path` module written in Murmur. A project file with the same name as a library module (`path.mur`, `files.mur`) makes the import an error until one is renamed (rejected: the project file wins; the library wins).

    ```murmur
    from files import read_file, append_file, list_folder
    from path import join, extension

    append_file(join("logs", "today.txt"), "started\n")!
    names = list_folder("logs")!       // List<String> ! FileError, sorted
    ```

    How the compiler reads the rest:
    - `append_file(path, contents)`, `delete_file(path)` and `create_folder(path)` give `Unit ! FileError`; `list_folder(path)` gives `List<String> ! FileError`; `file_exists(path)` gives a plain `Bool` (true for a folder too). `append_file` creates a missing file; `create_folder` makes missing parent folders and accepts a folder that is already there (like `mkdir -p`), and fails if a file is in the way. `delete_file` deletes files only; a folder is a `FileError` ("Is a directory"). There is no folder deletion yet.
    - `list_folder` gives names, not paths, sorted by their bytes, without `.` and `..`.
    - Effects: `read_file`, `file_exists` and `list_folder` read their path; the others write it. A folder is the same target as anything inside it, so `list_folder("logs")` waits for an earlier write of `logs/today.txt`, and `create_folder("logs")` comes before it; a file in another folder is a different target. The same rule applies at run time to paths held in bindings and parameters.
    - Inside `atomic { }`: `append_file` and `delete_file` are staged like `write_file` and only happen when the whole group succeeds; the group reads its own changes (`read_file`, `file_exists`, `list_folder` see staged files and deletions, never the temporary files). `create_folder` creates folders at once, since later writes inside the group need them, and a failed group removes the folders it created when they are still empty.
    - `path` works on text only, with `/` separators: `join(a, b)` (an absolute `b` replaces `a`), `parts`, `name` and `parent` (`String?`), `extension` and `stem` (a leading dot is not an extension: `.profile` has none), `is_absolute`, `normalize` (removes `.` and empty parts and resolves `..` without looking at the disk; `..` above `/` stays at `/`).

67. **Random numbers (decided in part).** Decided by Maxime on 2026-12-12: random numbers are pure generator values that the program passes along itself (rejected: drawing as an effect like `print`; both), and a draw gives a `Draw<T>` with fields `value` and `next` (rejected: a `Pair`, a `match` on a pair).

    ```murmur
    from random import Random

    generator = Random.seeded(42)          // or Random.from_system()
    roll = generator.int_between(1, 6)     // Draw<Int>
    coin = roll.next.bool()                // Draw<Bool>
    print("{roll.value} {coin.value}")
    ```

    How the library reads the rest:
    - `Random.seeded(seed)` is pure: the same seed gives the same draws on every machine and every run, with any number of threads. `Random.from_system()` seeds from the operating system; it is an effect that reads `/dev/urandom` (so it is ordered like a read of that file, and runs at most once per call).
    - Methods: `int_between(low, high)` (both included, any size of `Int`; `low` above `high` is a panic, a bug like a bad index), `float()` (from 0.0 included to 1.0 excluded, 53 random bits), `bool()`, `pick(items) -> Draw<T?>` (none for an empty list), `shuffled(items) -> Draw<List<T>>`.
    - The generator is a 48-bit linear congruential generator (the constants of `java.util.Random`), written in Murmur in `library/random.mur`. It is fine for games and simulations and NOT for secrets (keys, tokens, passwords).
    - `int_between` draws 32 more bits than the range needs and takes the remainder, so the bias is below one in four billion.
    - The graph now treats a value whose type is a class as exactly that class even when it comes from a parameter (classes have no subclasses), so calling a method on it is no longer left to the caller. This made `shuffled`, whose local function receives a `Draw` through `fold`, pure instead of "any target".

68. **Time (decided in part).** Decided by Maxime on 2026-12-12 and 13: the `time` module covers instants, durations, calendar dates and time zones read from the system's zone database (rejected: instants only; dates in UTC only). Clock reads follow the target rule strictly: `now()` acts on a `clock` target and is ordered only with other clock reads, so `finish = now()` may run before pure work written above it is done (rejected: a clock read waiting for everything above it; a `measure` helper). `sleep(duration)` is a pause: it waits for every statement above it in its block, and every statement below it waits for it (rejected: ordering it only with clock reads; leaving it out).

    ```murmur
    from time import now, sleep, Instant, Duration, Date, Zone

    paris = Zone.named("Europe/Paris")!
    meeting = Instant.parse("2026-12-13T15:00:00Z")!
    print(meeting.in_zone(paris))           // 2026-12-13T16:00:00+01:00
    print(Date.of(2024, 2, 29)!.plus_years(1))   // 2025-02-28
    sleep(Duration.of_milliseconds(500))
    ```

    How the library reads the rest:
    - Types (all plain classes; written in Murmur in `library/time.mur`):
      - `Instant`: nanoseconds since 1970-01-01T00:00:00Z.
      - `Duration`: nanoseconds, may be negative.
      - `Date`: year, month, day.
      - `Time`: a time of day.
      - `DateTime`: a date and a time with no zone.
      - `Zone`: a name and its offset changes.
      - `ZonedDateTime`: the date and time with the offset in force.
      - `Weekday`: an enum, Monday to Sunday. `to_string()` gives the day's English name (`Friday`), so a weekday can be printed (added after the sample programs, item 71).
      - `TimeError`: what parsing, `Date.of`, `Time.of` and `Zone.named` fail with.
    - Making values: `Date.of(year, month, day)` and `Time.of(hour, minute, second)` give `T ! TimeError` for days and times that do not exist. The plain constructors `Date(year = ..)` still exist (Murmur has no private fields), and are trusted as given.
    - Methods in place of operators: `plus`, `minus`, `since`, `is_before`, `is_after`, `equals`. Durations are made by `Duration.of_seconds(5)` and its siblings. `plus_months` and `plus_years` keep the day when the month has it and otherwise use the month's last day (Jan 31 plus one month is Feb 28 or 29).
    - Text is ISO 8601:
      - `Instant` prints in UTC with `Z`; `ZonedDateTime` prints with its offset (`+01:00`).
      - Fractions of a second appear only when there are some.
      - `Instant.parse` needs an offset or `Z`; `DateTime.parse` takes none and accepts a space for the `T`.
      - `Duration` prints like `1h 2m 5.5s`, `250ms` or `-1h`.
    - Zones:
      - `Zone.named("Europe/Paris")` reads `/usr/share/zoneinfo/Europe/Paris` (an effect, a file read) and keeps every offset change. Years after the file's last change follow the rule at the end of the file, up to 2200.
      - `Zone.local()` uses `TZ`, else where `/etc/localtime` points.
      - `Zone.utc()` and `Zone.fixed(offset)` need no file.
      - Once loaded, offsets are pure.
      - Names with `..` or a leading `/` are refused.
      - The database is the system's, so results can differ between machines with older zone data. A missing database is a `TimeError`.
    - Wall clock times in a zone (`DateTime.in_zone`): a time skipped when clocks go forward uses the offset before the change (02:30 on a spring-forward night is read as 03:30); a time that happens twice when clocks go back is the first one.
    - `sleep` in a `for` loop body pauses each iteration, but pure bindings computed ahead for later iterations (item 49) are not held back: only their timing could tell. A function that sleeps is not pure, so `map` with it runs in order.
    - `mur graph` no longer prints the functions of library modules, only the program's own.

69. **JSON (decided in part).** Decided by Maxime on 2026-12-13: both a `Json` value for any JSON and reading and writing the program's own classes, which the compiler generates from their fields (rejected: only one of the two). A field matches the key spelled exactly like it (rejected: also accepting camelCase; choosing a key style per call); JSON with other spellings goes through `Json`.

    ```murmur
    from json import parse, to_json, Json

    class User {
        name: String
        age: Int
        email: String?
    }

    user = parse<User>(text)!          // User ! JsonError
    print(to_json(user))                // {"name":"Ada","age":36,"email":null}
    data = parse(text)!                 // Json
    print(data.get("address").get("city").as_text() ?? "unknown")
    ```

    How the compiler reads the rest:
    - `Json` is an enum: `Null`, `Boolean { value }`, `Number { value: Float }`, `Text { value }`, `Array { items }`, `Object { fields: List<Pair<String, Json>> }`. Objects keep their keys in the order of the text, and repeated keys are kept (`get` finds the first).
    - `get(key)` and `at(index)` give `Json.Null` for something missing, so lookups chain. `as_text`, `as_number`, `as_int` (only for a whole number), `as_bool`, `as_array` and `as_object` give `T?`. `to_string()` gives compact JSON and `pretty(indent)` gives indented JSON.
    - `parse<T>(text)` is the one call in the language that takes type arguments; other functions still get theirs inferred, and `first<Int>(items)` is an error. Types that can be read and written are:
      - `Int`, `Float`, `Bool`, `String`;
      - `T?` (null or a missing key reads as `none`, and `none` writes as `null`);
      - `List<T>` and `Set<T>` (arrays);
      - `Map<String, T>` (objects);
      - classes, including generic and recursive ones, made of these, read and written field by field in declaration order;
      - `Json` itself.

      Enums, functions, generators and maps with other keys are a compile error at the call, which names the field at fault.
    - Reading is strict:
      - Extra keys are ignored.
      - A missing key is an error unless the field is optional.
      - An `Int` field needs a whole number (`2.0` is fine, `2.5` is not).
      - A `Float` field takes any number.
    - Errors are a `JsonError { path, message }`, where the path starts at `$` and adds `.key` and `[index]`: `$.items[2].name: expected text, found the number 3`.
    - Writing:
      - Whole numbers print without a fraction.
      - NaN and infinity print as `null`, since JSON has no form for them.
      - Text escapes `"`, `\` and control characters.
      - `Int`s beyond 2^53 lose precision, because JSON numbers are read as `Float`.
    - The parser follows RFC 8259: one value, with white space around it; no trailing commas; no leading zeros; `\u` escapes including surrogate pairs.
    - How it works: the checker records each `parse<T>` and `to_json` call with its type; `src/json.rs` writes Murmur functions for each type (in a generated file `<json>`), points the calls at them and checks the program again. `mur check` and `mur graph` leave out library and generated code.

70. **HTTP (decided in part).** Decided by Maxime on 2026-12-13:
    - Requests to the same exact URL, query included, are one target (rejected: the same path ignoring the query; the same host).
    - A status of 400 or more is a failure, not only a request that gets no answer (rejected: only network errors fail; one set of functions for each).
    - Both forms exist: `get(url)`, `post(url, body)`, `put(url, body)` and `delete(url)` for everyday calls, and `send(request)` for full control (rejected: only one of the two).

    ```murmur
    from http import get, post, send, Request
    from time import Duration

    page = get("https://example.com/")!             // Response ! HttpError
    print("{page.status} {page.header("content-type") ?? ""}")
    saved = post("https://example.com/notes", "hello")!
    request = Request.get("https://example.com/").with_header("Accept", "text/html")
    print(send(request.with(timeout = Duration.of_seconds(5)))!.body)
    ```

    How the compiler reads the rest:
    - `Response { status, reason, headers, body }`. Header names are lowercase in `headers`, and a header sent twice has its values joined with ", ". `header(name)` finds a header by its name in any case.
    - `HttpError { url, status, message, body }`.
      - For an error status, `status` and `body` hold what the server answered, and the message is the status line, like `404 Not Found`.
      - When no answer came (no connection, a bad URL, a timeout), both are `none` and the message comes from libcurl.
      - `to_string()` gives `url: message`.
    - `Request { method, url, headers: Map<String, String>, body, timeout: Duration }`.
      - Decided by Maxime on 2026-12-14, with default values (item 72): `get`, `post`, `put` and `delete` take optional `headers: Map<String, String>` (none by default) and `timeout: Duration` (30 seconds by default), as in `get(url, headers = Map("Accept" -> "text/plain"), timeout = Duration.of_seconds(5))`. Their URL stays known at compile time. `Request.get(url)`, `head`, `post(url, body)`, `put` and `delete` make a request with no headers, an empty body and a 30 second timeout. `with_header(name, value)` and `with(...)` change it.
      - The method is sent in capitals.
    - Bodies are text both ways. Redirects are followed, and compressed answers are decompressed.
    - Effects: GET and HEAD read their URL, and other methods write it, with the same rule as files. Reads of one URL may overlap, and a write waits for every earlier read and write of it.
      - A URL is compared as written, with no normalizing.
      - `get`, `post`, `put` and `delete` with a literal URL, or a name for one, have their URL known at compile time.
      - `send(request)` only knows its URL at run time, so it waits for earlier requests that may share it.
    - Requests inside `atomic { }` happen right away, and a failed group does not undo them, since the server has already seen them.
    - How it works: `library/http.mur` is written in Murmur. It calls two private compiler functions, `http_read` and `http_write`, which share one runtime function, `murmur_http`. That function loads libcurl with `dlopen` at the first request, so building a program needs neither curl's headers nor linking with it. A machine without libcurl gets a failure (`libcurl is not installed`), not a crash.
    - Tests: `tests/http.rs` starts a small server in the test and runs `tests/http/requests.mur` against it with 1 and 4 threads.

71. **What the sample programs found (decided).** Eight programs in `examples/` (a word counter, a JSON inventory tool, a CSV report, a meeting planner across time zones, a dice simulation, a note indexer, a to-do list on standard input and a URL checker) are run by `tests/examples.rs`. Most compiled at the first or second try, and the error messages pointed at the fix every time. One library gap was fixed (`Weekday` could not be printed; it now has `to_string`). Maxime answered every question on 2026-12-14; the answers are not built yet.
    1. **Effects inside `map` run one item at a time.** `urls.map(check)` where `check` does `get(url)` takes three seconds for three one-second requests, while three separate statements `a = check(u1)` ... take one second (item 49 only spreads `map` over the pool when the function acts on no target). Different URLs are different targets, so running the items together would follow the target rule. Should `map`, and `for` statements, run items at the same time when their targets differ at run time, keeping the order only between items that share a target? **Decided: yes, for `map` and for `for` statements** (rejected: only `map` and `for` expressions; keeping items in order). Built: item 79.
    2. **Timing a piece of work reads 0 ms.** `start = now()`, `get(url)`, `took = now().since(start)` gives 0 ms, because clock reads are ordered only with each other (item 68). The rejected `measure` helper, or a clock read that waits for the statements above it in its block, would make this work. Revisit? **Decided: `now()` waits for every statement above it in its block**, so timing before and after a piece of work just works (rejected: a `measure` helper; both; keeping the strict rule). This replaces the clock rule of item 68.
    3. **Narrowing a field.** `item.supplier ? " from {item.supplier}" : ""` is an error: only names narrow (item 23). Since nothing can change, narrowing a path of fields (`item.supplier`, `a.b.c`) is safe. Allow it? **Decided: any path of fields narrows like a name** (rejected: one field deep only; names only).
    4. **Many failures into one.** A lazy `for` cannot use `?` (item 29), and there is no way to turn a `List<T ! E>` into `List<T> ! E` (first failure wins), so reading every file of a folder needs a hand-written recursive function (`read_notes` in `examples/note_index.mur`). Add a list method for it, for example `list.all_or_failure()`, or allow `?` in a `for` expression that is consumed at once with `.to_list()`? **Decided: both**: `?` is allowed in a `for` expression consumed at once with `.to_list()`, and `list.all_or_failure()` turns a `List<T ! E>` into `List<T> ! E` (rejected: only one of the two; neither).
    5. **Program arguments and environment.** A program cannot read its command-line arguments or environment variables, so every example reads its input from standard input or a fixed path. Add them, for example `arguments() -> List<String>` and `environment(name) -> String?` in a `system` module? **Decided: a `system` module**, `from system import arguments, environment` (rejected: global built-ins; arguments only; neither).
    6. **Small library gaps** met while writing the programs: printing a Float with a fixed number of decimals (`1.1 * 3.0` prints `3.3000000000000003`, and the CSV report formats cents by hand); padding text to a width (`pad_start`, `pad_end`) for tables; splitting on runs of white space (`words()`); numbering items (`with_index()` or `zip`); sorting from largest to smallest without negating the key; and dropping the absent items of a `List<T?>`. Add these to the library? **Decided: all six**, with proposed names `Float.to_string_with(decimals)`, `pad_start` and `pad_end`, `words()`, `with_index()`, `sorted_by_descending()` and `present()` (rejected: only the formatting ones; only the list helpers; none).

    Smaller notes, no decision needed:
    - Error messages name library and imported types with their module (`time.Weekday cannot be printed`), though the program wrote `Weekday`.
    - `mur format` writes `(for x in items { ... }).to_list()` with parentheses and puts each call of the chain on its own line, and turns `(index + 2) -> (line ?? "")` into `index + 2 -> line ?? ""`, which is correct but harder to read.
    - `fold` used as a counting loop needs a parameter for the item it ignores (`turn` in `examples/dice.mur`).
    - `" 12".to_int()` is absent: numbers are not trimmed.

72. **Default values (decided in part).** Decided by Maxime on 2026-12-14: parameters and class fields can have default values, Kotlin style, written after the type (rejected: constants only; defaulted parameters anywhere in the list).

    ```murmur
    fun connect(host: String, port: Int = 80, secure: Bool = port == 443) -> String {
        "{host}:{port} secure={secure}"
    }

    class Request {
        url: String
        method: String = "GET"
        retries: Int = if method == "GET" { 3 } else { 0 }
    }

    connect("example.com")                  // port 80, secure false
    connect("example.com", 443)             // secure true
    connect("example.com", secure = true)   // skip `port` by naming `secure`
    Request("example.com", retries = 1)
    ```

    - A default is any expression. It can use the parameters (or fields) before it, and a method's default can use `self`. It is worked out at each call, after the arguments the call gives, so a default with an effect has it at each call that leaves the argument out.
    - Parameters and fields with defaults come after all the others; a required one after a defaulted one is an error. A call gives positional arguments first, then named ones (item 7), so naming a later parameter skips the ones in between.

    How the compiler reads the rest:
    - A default's type must fit its parameter. `?` in a default passes a failure up from the function being called, like `?` in its body. Naming a later parameter in a default is an error that says so.
    - Defaults belong to the declaration, not to its type. A function used as a value (`increment = add`), a function type and anything called through its `call` method take every argument. A class whose method has defaults still fits a shape whose method lists the same parameters.
    - Shapes cannot give defaults, for fields or methods.
    - A function declared inside a body cannot have defaults yet: the error says to move it to the top level.
    - `with` copies are unchanged: fields left out keep the copied value, not the default.
    - Reading a class from JSON (`parse<T>`) still needs every field in the text; using field defaults for missing keys could come later.
    - `mur check` shows signatures without the default values.
    - How it works (`src/defaults.rs`): the checker records each call that leaves arguments out, with the declaration and which arguments it gives. For each pair the compiler writes a helper beside the declaration, named with `#` (`connect#100`), that takes the given arguments, binds the others to their defaults in order, and calls the declaration with all of them; the call is pointed at it and the program is checked again. The effect graph and code generation see ordinary functions, so a default that names a file (`file: String = "log.txt"`) orders calls by that file. Helpers are left out of `mur check` and `mur graph`.

73. **Library additions from the sample programs (decided; item 71, question 6).** Decided by Maxime on 2026-12-14: all six. How the compiler reads them (names and details are my proposals):
    - `Float.to_string_with(decimals)` gives exactly `decimals` digits after the point (none for 0; below 0 counts as 0, above 100 as 100). It rounds the number's shortest decimal form, the digits `to_string` shows, half away from zero like `round()`: `2.5` gives `3`, `1.005` with 2 decimals gives `1.01` (C's `printf` would give `2` and `1.00`). It never gives `-0.00`. Infinity and NaN read as `to_string` gives them.
    - `String.pad_start(width, fill = " ")` and `pad_end(width, fill = " ")` add characters of `fill` before or after the text until it is `width` characters long, repeating `fill` and cutting it as needed (`"é".pad_start(4, "ab")` is `abaé`). `fill` defaults to a space (item 72); for a built-in method the compiler fills it in itself, with no helper function. A text already that long, or an empty `fill`, comes back unchanged.
    - `String.words()` splits at runs of white space (space, tab, line breaks) and drops empty pieces.
    - `List.with_index()` gives `List<Pair<Int, T>>`: each item with its position from 0 as `first`.
    - `List.sorted_by_descending(key)` sorts largest key first and, like `sorted_by`, keeps items with equal keys in their order.
    - `List<T?>.present()` gives the items that are there, as a `List<T>`. On a list whose items are never absent it is an error, since it would do nothing.

    ```murmur
    print(3.14159.to_string_with(2))                      // 3.14
    print("7".pad_start(3, "0"))                          // 007
    print("ab".pad_end(4) + "|")                          // ab  |
    print("  a  b ".words().join(","))                    // a,b
    print(["a", "b"].with_index().map(numbered).join(" ")) // 0:a 1:b
    print(people.sorted_by_descending(age_of).map(name_of).join(" "))
    print([1, 2, 3, 4].map(half).present().length())      // 2
    ```

    Noticed while testing: a Float literal cannot be written with an exponent (`1.5e21`), although Floats print that way; that would be a separate question.

74. **The `system` module (decided; item 71, question 5).** Decided by Maxime on 2026-12-14: a `system` module, `from system import arguments, environment` (rejected: global built-ins; arguments only; leaving both out). How the compiler reads it:
    - `arguments()` gives `List<String>`: the arguments after the program's name. `mur run file.mur a b` passes `a` and `b` on; a program from `mur build` gets them as usual.
    - `environment(name)` gives `String?`: `none` when the variable is not set, `""` when it is set but empty.
    - Neither changes while the program runs (Murmur has no way to set a variable), so reading them acts on no target, like a pure value.
    - Like `files`, `system` is a module of compiler functions with no Murmur source; a project file named `system.mur` makes the import an error until one of them is renamed.
    - Found while using it: there is no optional chaining. `given.get(1)?.to_int()` means "leave the function if absent", so a lookup that may be absent at two steps is written `(given.get(1) ?? "5").to_int() ?? 5`. A separate question if it comes up again.

75. **Narrowing paths of fields (decided; item 71, question 3).** Decided by Maxime on 2026-12-14: a path of fields narrows like a name (rejected: one field deep only; names only), so `item.supplier ? " from {item.supplier}" : ""` works. It extends item 23. How the compiler reads it:
    - A path starts at a binding or `self` and follows fields: `item.supplier`, `person.address.city`, `self.owner.email`. Calls, indexes and static members (`Zone.utc`) are not paths.
    - Every place that narrows a name narrows a path: `path? { }` (and after `path? { } else { exit }`), `path ? a : b`, and after `if path is none { exit }` or `if path is Failure(e) { exit }`. Fields holding `T ! E` narrow too.
    - It is sound because nothing can change: no binding is ever rebound while in scope and no field is ever written, so every read of the same path gives the same value, inside closures as well.
    - How it works: the checker narrows the path as if it were a local named by the path, and records each narrowed field read (`Checked.narrowed_fields`); code generation takes the absence or failure off exactly those reads.

76. **Reusing a list in place (how the compiler reads the spec's Memory section).** `items.append(item)` adds to `items` itself, instead of copying it, when two things hold. At compile time, this is the last read of the binding `items` on every path, and the function owns it (src/codegen/reuse.rs: no later statement of any enclosing block reads it, no other part of the surrounding expression does, and only blocks, calls, operators, `if`, `match` and `return` surround it). At run time, its reference count is 1, so no other value holds the list. The list then grows into spare room or doubles, so building a list one item at a time takes linear time instead of quadratic. Otherwise it is copied as before. Nothing a program can observe changes. Not covered yet: statements that run as tasks of a block (they borrow their inputs), loops, other methods (`append_all`, ...) and strings. Maps and sets: item 105.

77. **Collecting failures (decided; item 71, question 4).** Decided by Maxime on 2026-12-14: both ways (rejected: only one of them; neither). It relaxes item 29 for one case. How the compiler reads it:
    - A `for` expression that is the receiver of `.to_list()`, written `(for item in items { ... }).to_list()`, may use `?`, `return` and `fail`: the loop runs at once, in the function, as a `for` statement does, and the first way out leaves the function. Items after it are not computed. Any other `for` expression stays lazy and keeps the error, whose help now suggests `.to_list()`.
    - Such a loop runs its items in order, like a `for` statement whose body may leave (item 49): it is not spread over the pool. A `for` expression with no way out keeps the parallel generator.
    - `list.all_or_failure()` on a `List<T ! E>` gives `List<T> ! E`: every success, or the first failure in list order. On items that cannot fail it is an error. On `List<T? ! E>` absence is kept: it gives `List<T?> ! E`.
    - How it works: the checker records the consumed `for` expressions that have a way out (`Checked.eager_fors`); code generation runs them as a loop in place that adds each value to a growing list (`murmur_list_builder_*` in the runtime), released if the loop leaves early. `all_or_failure` shares `murmur_list_present` with `present()`.
    - Found while testing (an existing gap, not changed here): a list literal mixing a non-empty list and `[]`, such as `[[1], []]`, type checks but code generation cannot join `List<Int>` and `List<Never>`.

78. **Clock reads wait for the work above them (decided; item 71, question 2).** Decided by Maxime on 2026-12-14: `now()` waits for every statement above it in its block (rejected: a `measure` helper; both; keeping the strict rule). This replaces item 68's clock rule, under which `took = now().since(start)` written after a request could read 0 ms. How the compiler reads it:
    - A statement that reads the clock (`now()` itself, or a call to a function that does) comes after every statement before it in its block, like the first half of `sleep`. Statements after it do not wait for it unless they use its value, so work written below a clock read still starts at once.
    - Clock reads no longer need an order among themselves: within a block the rule above already orders them, and clock reads in different tasks (two calls running at the same time) may read the clock in either order. This keeps calls that time themselves free to run together.
    - In `mur graph`, the extra edges show as `after: 8 (clock)`.

79. **Items with effects run together when their targets differ (decided; item 71, question 1).** Decided by Maxime on 2026-12-14: `map` over a list, and a `for` statement over a list, run their items at the same time when the items act on different targets; items that share a target keep their order (rejected: only `map` and `for` expressions; keeping every item in order). How the compiler reads it:
    - It applies to `list.map(f)` where `f` is a top-level function, and to a `for` statement over a list whose body never leaves the function (`?`, `return`, `fail`). Pure functions and bodies keep item 49's batches and pipelines.
    - Each item's targets are known before it starts: a file or URL that is the item itself (the function's parameter, or the loop's variable, used as a path or URL), one written in the source, or one computed in the body. Before the items run, each item's files and URLs are compared with those of the items before it, the way paths are compared at run time (item 40: a folder and a file in it are the same target); an item waits for every earlier item it shares a file or URL with, unless both only read it.
    - The items cannot overlap, and run one after the other as before, when every item would wait for the one before it anyway: the body prints, sleeps, writes a file named in the source or a path computed in the body (any two items may write the same one), or calls code the analysis cannot see (a function value). A `for` statement that prints keeps item 49's pipeline: its leading pure bindings still run ahead.
    - Clock reads give items no order, so `urls.map(check)` where `check` times its own request runs every request at once.
    - A panic in an item works as in a block of statements: the items before it finish, the items after it that have not started are skipped, and the panic is raised once the running items are done.
    - The comparison costs a pass over pairs of items, which only happens when some item writes; reads alone never wait for each other.
    - `fetch_status` in `examples/` checks its URLs at the same time: three one-second requests take one second.
80. **Gaps found while writing the sample programs (decided).** Maxime asked on 2026-12-14 to fix all of these in one go; optional chaining (`a.get(1)?.x` giving `X?`) is left out for now, at his request, since `?.` already means "pass absence up, then read". How the compiler reads each:
    - **Float exponents.** `1.5e3`, `2e-8` and `6.02E+23` are `Float` literals; a number with an exponent is always a `Float`, even without a point. `e` must be followed by digits (with an optional sign), so `3.e` is still `3`, `.`, `e`. A literal too large for a `Float` (`1e999`) is an error. The formatter keeps the literal as written.
    - **Printing lists, maps, sets and pairs.** `List<T>`, `Set<T>`, `Map<K, V>` and `Pair<A, B>` get a `to_string()` when every part can be printed: it has `to_string`, or it is an optional of such a type. That makes them printable and usable in `"{...}"`. They show the way they are written in Murmur: `[1, 2]`, `Map("a" -> 1)`, `Set(1, 2)` (in key order), `1 -> "x"`, empty ones as `[]`, `Map()`, `Set()`. Strings inside are quoted with the source escapes (`\"`, `\\`, `\n`, `\t`, `\{`), absent items show as `none`, other items use their own `to_string` (whose effects count, as in item 38), and a pair inside a pair is put in parentheses (`1 -> (2 -> 3)`), since `->` does not chain. A plain string printed on its own is still not quoted.
    - **Empty items take their type from the items next to them.** In `[[1, 2], []]` the checker already found `List<List<Int>>`; code generation now builds each item with the list's item type, so the empty list (or `Map()`, `Set()`) becomes a `List<Int>`, at any depth (`[[[1]], [[]]]`).
    - **Built-ins as values.** A built-in function (`print`, `read_line`, `panic`, the `files`, `system` and `time` functions) and a method of a built-in value (`text.uppercase`, `items.append`, `ages.get`) can be passed or bound like any function: `[1, 2].map(print)`, `names.filter("murmur".contains)`, `read = read_file`. The compiler writes a small Murmur function for each (src/values.rs) that calls the built-in; a method's value is held by the function value from the moment it is taken, like a bound method of a class. Not covered: `to_json` (its parameter can be of any type), generic list methods (`map`, `filter`, `fold`, `sorted_by`, ... whose types depend on the function passed), and a method taken inside a generic function where the value's type is a type parameter (an error says to wrap it). `print` takes any printable value, so like a user function whose parameter is a shape, it can be passed where the item type is known (`items.map(print)`), but `show = print` followed by `show(1)` is still a code generation error.
    - **Failures of a class or enum.** `Failure(FileError { path, .. })` covers every failure, so a later arm `contents => ...` gets the plain value (it used to stop compilation with an internal error). Failure arms that together name every variant of the enum a failure carries (`Failure(Problem.Gone { .. })`, `Failure(Problem.Bad { .. })`) cover every failure too.
    - **Pairs of enum variants.** Two values of one generic class whose type arguments join, such as `"a" -> Shape.Circle(...)` and `"b" -> Shape.Square(...)`, join to the class filled in with the joined arguments, `Pair<String, Shape>`, in lists, maps and branches, instead of a shape holding only the fields both share. This works for any generic class, not only `Pair`.
    - **Listing a folder after changes inside it.** The dependency graph stopped looking back for a folder's earlier effects at the first write to a file inside it, so `list_folder("out")` after `create_folder("out/sub")` and `write_file("out/a.txt", ...)` waited only for the write. A write to a file inside a folder no longer ends the search for the folder itself; writing the folder itself, or a folder around it, still does. Writing `out/a.txt` still does not wait for `create_folder("out/sub")`, since siblings are different targets: create `out` first when a write needs it.

81. **SQL databases: SQLite and Postgres (decided in part).** Decided by Maxime on 2026-12-14, one question at a time:
    - Both drivers are fully native: SQLite (3.51.1) and Postgres's protocol are built into the runtime; no client library or service is needed at run time. For Postgres TLS, the Mbed TLS source (3.6.5, Apache-2.0) is bundled and the system's trusted certificates are used (rejected: no TLS in this version; writing TLS ourselves).
    - The system knows the schema, so it knows every side effect; whatever does not fit it at run time fails. The schema is declared in Murmur and the compiler writes the CREATE statements (rejected: a `.sql` schema file; reading the live database while compiling). On first use, a database holding none of the declared tables is created, any other must match exactly or every statement fails with a `SqlError` (rejected: create what is missing; ignore differences). Migrations are for a later version.
    - Declaration: `database Shop on location { table User { ... } view ... trigger ... }`. The location belongs to the block ("the table is already linked to a database"), so tables are used directly anywhere: `User.filter(...)` (rejected: a database value, `db.User.filter`). Table names in SQL are the class name in snake case, singular (`OrderItem` is `order_item`).
    - A Django-like model API on each table class: `filter`, `get`, `create` and the rest; `Shop.query` and `Shop.execute` stay for raw SQL, and `query` infers its rows' type from the schema.
    - Conditions are Murmur expressions compiled to SQL with bound values: `User.filter(User.age > 18 && User.name.starts_with("A"))` (rejected: Django's `age__gt = 18`; equality only plus raw WHERE text).
    - In raw SQL, `{value}` is always a bound parameter and the SQL must be a string literal (rejected: `?` placeholders with a list of values; both). A statement the compiler cannot read is a compile error unless the tables it may change are listed: `execute("...", tables = [User])` (rejected: making it a barrier on the whole database; a plain error).
    - Effects: each table is a target; reads of a table overlap, writes do not. `atomic { }` is a real transaction, and an `atomic` block using more than one database is a compile error (rejected: committing one after the other).
    - References: `user: User` makes the field `user_id: Int`, and `order.user` fetches the user with no `get` call, typed `User ! SqlError` (rejected: a plain `User` that panics), reading the user table. Filters follow references (`Order.user.name == "Ana"`). Reads of a reference in a loop are noticed and fetched together, so there is no N+1.
    - One pull request for everything.

    My readings, told to Maxime and not individually confirmed:
    - Every table has an implicit `id: Int` key given by the database. Column types are `Int`, `Float`, `String`, `Bool`, with `T?` nullable; `unique` after a type. A field default that is a literal becomes the SQL default, and any default makes the argument optional in `create`. `on delete cascade | clear | restrict` (restrict by default; `clear` needs an optional reference). Triggers are named: `trigger audit after insert on Order { "SQL; SQL" }`. Views are read from raw SQL only.
    - The model API: `filter`, `exclude`, `order_by` (`User.age.descending()`), `limit`, `skip`, then `all`, `first`, `get`, `count`, `exists`, `update(name = ...)`, `delete`; on the table: `get(condition)`, `create(...)`, `all`, `first`, `count`, `exists`; on a row: `save()` and `delete()`. `create` takes the referenced id (`Order.create(user_id, total)`). Conditions support comparisons, `== none`, `&&`, `||`, `!`, a `Bool` column alone, and `starts_with`, `ends_with`, `contains` (matched literally) and `is_empty` on strings.
    - Postgres URLs and `sslmode` are read like libpq (`prefer` by default); one pool of connections per database; an `atomic` block inside another is a savepoint. A database's commit failing at the end of an `atomic` block panics, like a failed rename of a staged file.
    - "Matches exactly" for Postgres compares, through the catalog, the declared tables' columns (name, type, not null), keys, unique columns, references with their delete rule, and triggers with their function's source, and allows no undeclared trigger or rule on them; defaults are not compared (the API always gives every column) and views are only required to exist. Other tables may exist in both databases. On SQLite, each declared CREATE statement must be in `sqlite_master` as written, and SQLite's authorizer also checks, at run time, that every statement touches only the tables the compiler expected.
    - Fetching ahead happens for `for` statements (and `name = for ...` bindings, and nested loops) over a `List` of rows, for references read on the loop's row. To keep what the loop sees unchanged, rows fetched ahead are used only while their table has not been written by the program since; after a write, each row is fetched again on its own. `map` with a function is not covered yet.
    - A statement's tables include what the schema adds: the tables a view reads, a trigger's statements, cascades, and (SQLite reads them) the tables on both sides of a reference. A model query reads every table its conditions could reach through references.
    - `MURMUR_SQL_LOG=1` prints every statement to standard error.

    How it works: `src/sql/mod.rs` turns each `database` item, before type checking, into Murmur classes written as text with names containing `#` (which source files cannot write), and rewrites the calls whose arguments the compiler must read (conditions, raw SQL) into calls taking SQL text and encoded values. `src/sql/analyze.rs` reads SQL: the tables touched and how, and each result column's type. Every statement goes through the private `sql.sql_run`, whose literal list of tables the effect analysis reads (`Target::Table`). The checker types `order.user` from the generated `fetch#user` method and records it (`Checked.fetches`); `src/sql/fetch.rs` writes the calls and the fetching ahead, then the program is checked again. `build.rs` compiles SQLite, Mbed TLS and `runtime/tls.c` once into an archive inside `mur`; `runtime/sql.c` is compiled with programs that use databases.

    Found while building it (fixed here): a program's own function named `main` clashed with the C entry point at link time; `Float.to_string` printed whole numbers of two or more digits with an exponent (`40.0` as `4e+01`).

82. **Schema migrations (decided).** Decided by Maxime on 2026-12-14, one question at a time:
    - Migrations are generated files, as in Django: `mur migrations make app.mur` compares the declaration with what the existing migrations lead to and writes a Murmur file of steps, committed and editable; it asks about renames (rejected: comparing with the live database each time; hand-written migrations only; comparing plus hand-written steps).
    - They run when asked: `mur migrate app.mur`. A program that finds migrations still to apply fails with a `SqlError` naming them, unless its database is declared with `migrate on open` (rejected: explicit only; always on first use).
    - Steps that lose data are marked in the file: `destructive drop User.age`; the generator writes the word, and a step missing it is a compile error. Marked steps then apply like any other, `migrate on open` included (rejected: a `--allow-destructive` flag; both; no guard).
    - Data changes are Murmur code, a `data { }` block run with the tables as they were at that migration, like Django's historical models; each migration keeps its own generated classes (rejected: SQL `run` steps; both; schema only).
    - Lock risk: Maxime found every way of running locks in migrations risky, and rejected one transaction per file. Changes that would lock or rewrite a table are split by the generator: expand (add the column optional), backfill (a `data` block), contract (make it required, drop what is gone). Expand and contract are simply consecutive files, applied one after the other in the same `mur migrate` like any migration, each file short (rejected: short locks with batched data; marking `locking` steps; a separate contract command).
    - A running program accepts exactly its own schema: a database migrated by a newer program fails with a `SqlError` (rejected: newer schemas that only add; any schema it knows).
    - Applied migrations are known by name only: no checksum, no warning when an applied file changes ("if it was applied already, it's no longer our problem": files may change for tests or because a library changed).

    My readings, told to Maxime with no objection:
    - The files of database `Shop` declared in `app.mur` are `migrations/Shop/NNNN_name.mur` next to `app.mur`, applied in name order. `mur migrations make` asks its rename questions on the terminal; `--name label` names the file.
    - A new database is created from the declaration with every migration recorded (data blocks do not run). A database without history that matches the first migration is given it as had by `mur migrate` (a database made before migrations existed).
    - Each file is one transaction, recorded in the table `murmur_migration (database, name, applied)`. On Postgres an advisory lock serializes two `mur migrate` runs. On SQLite, column changes rebuild the table (foreign keys off during the file, `foreign_key_check` before commit).
    - `migrate on open` runs before the program's first statement.
    - A step `move T.c after b` (my addition) changes only the column order, so the generator can keep the declared order after renames and type changes. Postgres cannot reorder columns, so the compiler now spells out `*` and INSERTs without column lists in raw SQL with the declared columns, which keeps results in the declared order on both databases.
    - Steps: create/drop/rename table, add (with `after`), drop, rename, move and change column, create/drop view and trigger, then `data`. A type change is a new column `c_new` filled from the old one (converted when plain: `Int` to `Float`, anything to `String`, `Bool` to `Int`; otherwise a `TODO_` value that does not compile), then the old one dropped and the new one renamed. A required column without a default gets a `TODO_c` value in the backfill.
    - A declaration that differs from what its migrations lead to is a compile error naming the first difference, so a schema change cannot ship without its migration.

    How it works: `src/modules.rs` loads `migrations/<Db>/*.mur` as modules; `src/sql/migrate.rs` replays each file's steps onto the schema (checking `destructive`), writes its SQLite and Postgres statements, and gives a file with `data` its own historical copy of the database; `src/sql/make.rs` is the generator. `src/sql/mod.rs` adds a fifth schema section (the migration names) and a `migrate#` function whose statements use the target `#migrate`, a barrier in the effect graph. `runtime/sql.c` checks the history on first use (`schema_ready`) and applies files (`migration_command`).

83. **What the library sample found (decided).** `examples/library.mur` is a small lending library: members, books and loans, lending checked inside `atomic`, references read in loops (fetched ahead, two queries per loop), a raw SQL report, and a schema built by four migrations from `mur migrations make` (initial; expand with a renamed column; backfill; contract). It prints the same on SQLite and Postgres, and an old database made by the first migration's program is brought up to date by `migrate on open`, its `data` block included. Fixed on the way: `update` on a query given by a function (`fun open_loans() -> Loan.Query`) was not rewritten when another table, or a migration's historical copy of the table, had the same column. Maxime asked on 2026-12-14 to build every gap it found, in the same pull request:
    1. **`update` computes from columns**: `update(copies = Book.copies - 1)` runs in the database (`"copies" = ("copies" - ?)`), with the table's own required columns, program values as parameters, `+ - *` on numbers, `/` on `Float`, `+` (`||`) on `String`; anything else is a compile error saying so.
    2. **`order_by` follows references**: `Loan.order_by(Loan.member.name)` orders by a scalar subquery per reference. Keys that may be `NULL` (optional columns, anything through a reference) sort it first on both databases (`NULLS FIRST`, `DESC NULLS LAST`), as SQLite does by default.
    3. **The URL picks the driver (decided):** `database Shop on connect(environment("DB") ?? "sqlite:shop.db")`: `sqlite:path`, `sqlite:///absolute`, `sqlite::memory:`, or `postgres://` / `postgresql://`; any other URL fails every statement with a `SqlError` (rejected: two locations in the declaration; one driver per block).
    4. **`atomic` on Postgres is serializable and runs again on conflict (decided):** the transaction is `SERIALIZABLE`; a statement or commit failing with SQLSTATE 40001 or 40P01 runs the outermost `atomic` block of the thread again, after a random pause growing with each try, up to five tries, then the `SqlError` passes up (a conflict found only at the commit of the fifth try panics, as other commit failures do). Prints and files are held, so a retry is invisible (rejected: serializable with the failure left to the program; row locks with `.locked()`). Reading of mine: the retry runs alone. Every atomic transaction takes a shared advisory lock as its first statement; a retry takes the same lock exclusively as a session lock before `BEGIN`, so its snapshot starts after the transactions running end, and new ones wait for it. Without that, four programs adding to one row in a tight loop failed after five tries; with it, eight programs lose and fail nothing (`tests/sql.rs` races four).
    5. **Backfills are one statement**: `mur migrations make` writes `Member.filter(Member.joined == none).update(joined = TODO_joined)?`, with a comment saying how to give each row its own value. Type changes still save rows one by one, since conversions are not in `update` yet.
    6. **A leftover `TODO_` value** gets the help "`mur migrations make` left this for you: replace it with the value the rows that exist get".
    7. **Strings may span lines (decided):** a plain `"..."` holds line breaks and indentation as written (rejected: triple-quoted strings; joining adjacent literals). This reverses the parser choice of 2026-12-11. The formatter keeps such strings as written and measures only their first line. An unterminated string now runs to the end of the file, which its error says.

    Left as is: `create` takes `member_id` while conditions take rows; mixing a program's errors with `SqlError` goes through a shape (`type Problem = { message: String, fun to_string() -> String }`); settings are functions, since functions do not see top-level bindings.

84. **Annotations and the `server` module (decided).** Maxime asked for a built-in module to write web servers the way FastAPI does, designed together one question at a time on 2026-12-14:
    1. **Routes are declared with annotations, added to the language**: `@app.get("/users/{id}") fun show(id: Int)` (rejected: a `server` block like `database`; a list of routes made of plain functions).
    2. **Annotations are user-definable wrappers**, as in Python: an annotation names a function that takes the annotated function and gives the one to use instead (`@logged`, `@retry(3)`) (rejected: compile-time markers known only to the library; user-declared metadata).
    3. **Routes attach to an app**: `app = Server(title = "Shop")`, `@app.get(...)` in any file, the compiler gathers every route of the app; `app.serve(port = 8000)` runs it; routers let routes live in other files (rejected: the annotation makes a `Route` value listed in `serve`; serving every route of the program).
    4. **Parameters are inferred, with optional markers**: a name in the path is a path value; `Int`, `Float`, `String`, `Bool` and lists of them are query values; a class is the JSON body; `Header<T>`, `Cookie<T>` and `Query<T>` say so when needed; `T?` or a default makes it optional (rejected: inferred only, headers through `Request`; always explicit).
    5. **Answers are return values, and failures carry their status**: `-> User ! NotFound`; the value is sent as JSON (200, or the route's `status = 201`); the failure class has `fun status() -> Int` and is sent as JSON; `http.Response` gives full control (rejected: always a `Response`; one built-in failure class).
    6. **Validation**: an automatic 422 listing each problem (where, field, why), plus an optional `fun validate() -> Self ! Invalid` on a class, run once it is decoded (rejected: types only; constraint annotations on fields).
    7. **Shared logic**: dependencies as default values, `user: User = depends(current_user)` (the dependency reads its own parameters; its failure is the answer), and `@app.middleware` functions around every request (rejected: dependencies only; middleware and wrappers only).
    8. **API docs**: `/openapi.json` written by the compiler and `/docs` loading Swagger UI from a CDN, both can be turned off; plus `mur openapi app.mur` (rejected: a page bundled in `mur`; the file only).
    9. **Effects across requests are ordered per target, in arrival order**: requests run at the same time; writes of a later request to the same table, file or URL wait for an earlier one's (rejected: no ordering; a whole request waits for the earlier ones).
    10. **Every handler is atomic**: a failure or panic undoes its database and file writes; `atomic = false` on a route turns it off (rejected: opt in; never).
    11. **Scope: everything in one pull request**: HTTP/1.1 with keep-alive, HTTPS over the bundled Mbed TLS, static files, a test client, streamed answers and websockets (rejected: the core only; plain HTTP only).
    12. **Websockets are event functions with state**, Elm style: `on_open`, `on_message`, `on_close`, the state passed along and never changed (rejected: a socket value and a loop reading messages; a stream in and a stream out).
    13. **A websocket is an annotated class with pure replies**: `@app.websocket("/chat") class Chat { count: Int = 0 }`; `on_message(text) -> Reply<Chat>` gives `Reply(state, send = [...])` and the server sends (rejected: a `socket.send` effect; three functions in the annotation).
    14. **Broadcast goes through topics, delivered as events**: `Reply(join = ["room"], publish = [Pair("room", text)])`; members get `on_topic(topic, text) -> Reply<Chat>`, or the text as it is when the class has no `on_topic`; HTTP handlers publish with `app.publish(topic, text)` (rejected: straight to the clients; no broadcast).
    15. **Wrappers are typed with argument packs**: `fun logged<Arguments, R>(handler: (...Arguments) -> R) -> (...Arguments) -> R`, with `fun wrapped(...arguments: Arguments) -> R { handler(...arguments) }` inside; the annotated function keeps its signature, which routes and docs read (rejected: exact signatures only; an opaque `Call` value).

    My readings, told to Maxime as I built it:
    - `@retry(3)` calls `retry(function, 3)`: the function first, then the annotation's arguments. Several annotations apply from the bottom up. Murmur has no globals, so the annotated name stands for a function that applies the wrapper at each call; a wrapper's local state does not outlive a call (state belongs in a file or a database).
    - A function with an argument pack is specialized for each function it wraps, at compile time; it can only be used as an annotation (`...` anywhere else is an error saying so).
    - Routers: `users = Router(prefix = "/users", tags = ["users"])` in any file, and `Server(routers = [users])` where the server is declared (rather than `app.include(users)`, which would need a statement in an imported file). A router no server includes is a compile error. Middleware belongs to the server.
    - Route options are literals: `status`, `media_type`, `summary`, `tags`, `atomic`. `post` answers 201 unless it says otherwise. A default value of a route parameter cannot use the earlier parameters (it is computed by the server before the call); a body is always required.
    - A handler giving `()` answers 204; `String` answers `text/plain`; a `Generator<String>` is streamed with chunked encoding, each text sent as it is made; the stream itself runs after the handler's atomic part.
    - `app.serve(port = 8000, host = "127.0.0.1", tls = none)` listens until SIGINT or SIGTERM, then gives the requests already started 10 seconds, closes websockets with "going away", and returns; it fails with `ServerError` when it cannot listen or read the TLS files. `port = 0` picks a free port; it prints where it listens and one line per request on standard error.
    - `app.test(request)` answers an `http.Request` without a network (the `url` is the path and query), middleware and checks included, and gives the `http.Response`.
    - Each connection has a thread of its own, where the handler's statements run in order (the thread pool stays the script's). Inside a handler's atomic block, the first write to a file claims the file until the block ends; a request that arrived later waits for an earlier request's claim, and a request that arrived earlier takes a claim back from a later one, which is undone and runs again (as for a Postgres conflict, up to five tries). A wait of more than two seconds also gives way, so a wait the other way on a database cannot lock both. Prints and publishes go out when the handler commits; databases order the writes to a table with their own transactions. So of decision 9, only writes are ordered: reads overlap, as everywhere (item 41).
    - Bodies up to 32 MB, websocket messages up to 16 MB; a quiet websocket is pinged every 30 seconds; a panic answers 500 and is printed, and the server goes on.

    How it works: the lexer has `@` and `...`; the parser makes `Item::Annotated`, `Item::App` (a top-level `x = Server(...)` or `Router(...)` in a file that imports them), rest parameters (`TypeKind::Pack`) and spread arguments. Before checking, `src/web/annotations.rs` expands annotations into chains of functions (`f#0` the original, each wrapper applied in turn, specialized for argument packs) and collects routes, middleware and websockets; `src/web/generate.rs` writes, as Murmur text parsed like a file of its own, one function per route that reads and checks each parameter from a `server.Context`, calls the handler (inside `atomic`) and turns its value or failure into a `Response`, one per websocket class, and `app#app()` building a `server.App` with the routes, the middleware, the sockets and the OpenAPI document (`src/web/openapi.rs`). Uses of `app` become calls of `app#app()`. `library/server.mur` matches paths, runs middleware and encodes requests and answers as length-prefixed fields for the runtime. `runtime/server.c`, compiled with programs that serve, is the native server: it accepts connections, reads HTTP/1.1 (chunked bodies, `Expect: 100-continue`, pipelining), serves static files, speaks websockets, keeps the topics, holds publishes until the handler's group commits, and calls the program's answer function for each request; `runtime/tls.c` gained the server side of TLS, SHA-1 and Base64.

85. **Deploying web apps (decided).** After the `server` module, Maxime asked for web apps to be easy to deploy. One choice was his, on 2026-12-14: the [Dockerfile](../deploy/Dockerfile)'s runtime stage is **`debian:bookworm-slim`** with `curl` and `ca-certificates` (rejected: distroless, which has no shell, no `curl` for a health check and no `libcurl` for the `http` module; Ubuntu 22.04, a little bigger for no gain). My readings, written up in [deployment.md](deployment.md):
    - The build stage installs `mur` with `install.sh` (`MUR_VERSION`, default `nightly`) and a C compiler, and compiles the app; only the program goes to the runtime stage, which runs it as a user of its own, as process 1 (so `docker stop` sends it SIGTERM), with `HOST=0.0.0.0`, `PORT=8000`, a `/data` volume for SQLite and a `HEALTHCHECK` on `/health`.
    - Settings stay the app's: the server reads no environment variable by itself, and `serve` keeps listening on `127.0.0.1` unless told otherwise. The page shows the few lines that read `PORT`, `HOST`, `DATABASE_URL` and `TLS_CERT`/`TLS_KEY`, which [deploy/example/app.mur](../deploy/example/app.mur) uses.
    - The server does not trust `X-Forwarded-For` by itself, since any client can send it; a handler behind a proxy reads it as a `Header<String>?`.
    - Migrations run either with `migrate on open` or with `mur migrate` from the image's build stage (`docker build --target build`) before the new version starts; both take the same Postgres lock.

86. **Web server speed (how the runtime reads the spec, nothing observable changes).** Measured with `benchmarks/server/` (see benchmarks/README.md), then:
    - An `atomic` block that only reads a SQLite database begins a plain `BEGIN` there instead of `BEGIN IMMEDIATE`: it reads one snapshot, which gives what running it alone would, without holding the write lock, so read-only handlers run together. The compiler passes each block the databases it may write, from the graph's effects (`atomic_writes` in src/codegen/lower.rs); a call it cannot follow (`Target::Any`, a parameter's effects) counts as writing every database. Blocks that may write still begin `IMMEDIATE`, and take their turn inside the program first (`writer_take` in runtime/sql.c), woken as soon as the one before ends rather than sleeping in SQLite's busy handler.
    - Threads outside the pool (a server's connections) count live objects in a thread-local of their own; they shared one slot, a cache line every connection wrote.
    - The server reads the request it hands to Murmur with `server_fields` (a compiler function of the `server` module, in C), not a Murmur loop that sliced the text once per field; `String.length` and character positions count 8 bytes at a time; the request log is one `write`, and `stdout` is flushed after a request only when the handler printed.
    - Strings of one ASCII character made by `characters()` and `split` are shared, never freed (like literals); the JSON reader adds each run of plain characters of a string at once.
87. **Signing in, forms and the server's ready-made middleware (decided).** After the `server` module (item 84), Maxime asked on 2026-12-14 for what real apps still needed: cookies and sessions, password hashing, tokens, basic and bearer authentication, CORS, rate limits, body limits and security headers. Decided one question at a time:
    1. **Sessions hold only who is signed in, and handlers stay pure.** A handler answers `SignIn(user.id)` or `SignOut()`, and a parameter `SignedIn<T>` reads who is signed in (401 when nobody is; `SignedIn<T>?` gives `none`). The session middleware does the work: it reads and seals the cookie, and turns the answers into `set-cookie`. Data such as a cart belongs in the database (rejected: general session data returned with an `Answer<T>(value, session = ...)` wrapper; `session.save(...)` effects).
    2. **The session lives in an encrypted cookie by default, and a store is optional**: `sessions(secret)` seals the value into the cookie (AES-256-GCM); `sessions(secret, store = memory_store())`, or a `SessionStore` made of three functions over a database table, keeps it on the server under a random id, so that signing out forgets it at once (rejected: the cookie only; memory only; a database only).
    3. **Tokens: both kinds.** The sealed token of the session also works as a bearer token (`SignIn(id, token = true)` answers it; `SignedIn<T>` reads `authorization: Bearer` as well as the cookie), and the new `security` module has `encode_jwt` / `decode_jwt` (HS256 only) for other services (rejected: sealed tokens only; JWT only).
    4. **Passwords are hashed with Argon2id**, written natively in the runtime (with BLAKE2b), checked against RFC 9106's test vector and against Python's `argon2-cffi` both ways; hashes are PHC strings with OWASP's settings (19 MiB, 2 passes, 1 lane) (rejected: PBKDF2-SHA256; scrypt).
    5. **CORS, rate limits and security headers are ready-made middleware, listed on the server**: `Server(middleware = [cors(...), rate_limit(...), security_headers(), sessions(...)])`, in order, before the `@app.middleware` functions. The body limit is a server setting, `Server(body_limit = ...)`, since the body is read before any middleware runs (rejected: server settings with per-route options; both).
    6. **Forms and uploads too**: `Form<T>` reads `application/x-www-form-urlencoded` and `multipart/form-data` bodies into a class; a file is an `Upload` (name, media type, size, and a temporary file deleted once the request is answered, with `save(path)`), since Murmur has no byte type (rejected: forms only; neither).

    My readings, told to Maxime as I built it:
    - `Bearer` (a `String` inside the handler) and `Basic` (user name and password) are parameter markers like `Header<T>`; without them the answer is a 401 with `www-authenticate`. They and `SignedIn<T>` are read before every other parameter, so a request from nobody gets a 401 rather than a 422.
    - `sessions` needs a secret of 32 characters or more (it panics otherwise, as `seal` does). The cookie is `HttpOnly`, `SameSite=Lax`, and `Secure` over HTTPS. A request that changes something (not GET, HEAD or OPTIONS) and is signed in by its cookie is refused with a 403 when its `origin` header names another site: with `SameSite=Lax`, that stops cross-site request forgery without tokens in forms.
    - `SignIn` answers a 204, or a 303 with `redirect = "/home"`; with `token = true`, a 200 with `{"access_token", "token_type": "bearer", "expires_in"}`. A `SignIn` or `SignOut` answer on a server without `sessions` panics with a message saying so.
    - `rate_limit(requests, per = duration, key = client_address)` is a token bucket kept in the server's memory, per key; it answers 429 with `retry-after`, and `ratelimit-limit`, `-remaining` and `-reset` on every answer.
    - `security_headers()` sets `content-security-policy: default-src 'self'` except on `/docs` (Swagger UI comes from a CDN), and `strict-transport-security` only over HTTPS.
    - `http.Request` gained `client` (the client's address) and `attributes` (what the server attaches: `scheme`, `signed_in`, the parts of a multipart form); `http.Response` gained `with_cookie(...)`. Several `set-cookie` lines travel in one header value joined by newlines, which the runtime sends as separate lines.
    - A form's `Bool` is false when the field is not sent (an unchecked checkbox). An empty file input is no file.
    - The `security` module seals and signs texts, not values: a library function cannot call `to_json` or `parse<T>` on its own type parameter yet, so `seal(to_json(claims), secret)` and `parse<Claims>(unseal(token, secret)?)` are written by the caller.
    - Websockets do not read `SignedIn<T>` yet: their `on_open` is getting general parameters in another pull request, and signing in can follow it.

    Fixed on the way: a value of a non-generic enum got the concrete type of any other enum with the same shape, so `Json.to_string()` ran `Weekday.to_string()` (printing `Sunday`) when a program imported `time` before `json`. Each enum now has a concrete type of its own.

    How it works: `src/web/generate.rs` reads the new markers (`Form<T>`, `SignedIn<T>`, `Bearer`, `server.Basic`) and answers (`SignIn<T>`, `SignOut`); `src/web/openapi.rs` describes form bodies, `securitySchemes` and 401 answers. `library/server.mur` holds the middleware; `library/security.mur` the new module. `runtime/server.c` parses multipart bodies while they are still bytes, writes files to temporary files and deletes them after the answer, enforces the body limit, and keeps the rate-limit buckets and the memory store (`murmur_server_state`). `runtime/argon2.c` (Argon2id, BLAKE2b) and AES-GCM in `runtime/tls.c` are compiled into the bundled library; `runtime/security.c` is added to programs that use the `security` module.

88. **What the task board sample found (decided).** `examples/task_board.mur` is a JSON API for a team's tasks, built on the `server` module and a `database` block: a sign-in dependency reading the `authorization` header, path, query and JSON body parameters, `validate` on bodies, failure classes with their status, two middleware (CORS with its preflight answer, a version header), an atomic "take a task" that two members cannot both win (checked with 20 concurrent pairs over the network), a CSV streamed from a generator, a websocket following the board through a topic, and its schema from `mur migrations make`. Run with no argument it plays a scripted session through `app.test` (checked by `tests/examples.rs`); with `serve` it listens on port 8000.

    Fixed while writing it:
    - A handler or dependency failing with a shape (`-> Task ! ApiError`, `type ApiError = { message: String  fun status() -> Int }`) was refused as having no `status`, and `to_json` refused shapes. A shape that requires `status` is now accepted, and a shape is written as JSON as the fields it requires (it cannot be read: there is no class to make).
    - `parse<T>`, and so request bodies, required every field, even those with a default value: a missing field now takes its default (`notes: String = ""`). The JSON reader builds the value from the required fields, then reads each defaulted field only when the key is there.
    - `http.Request` had no `patch` or `options`, and its `timeout` had to be given to build one by hand; it now defaults to 30 seconds.
    - The OpenAPI document left out what dependencies read (the sign-in header) and fail with; they are now listed on each route that uses them, and a failure class whose `status` is a literal number is listed under that status instead of `default`.
    - `@app.websocket("/boards/{board}")` said the path was not a string; it now says a websocket's path takes no parameters (it now does: see 5 below).

    The gaps it found, all fixed in a follow-up pull request on 2026-12-14. Two choices were Maxime's; the rest were clear:
    1. **Turning one failure into another (decided: both).** A failing value has `.map_failure(change)`, giving `T ! F` from `T ! E` and a `(E) -> F` (`Task.count().map_failure(Unavailable.from)?`). And `?` converts by itself when the function's failure class has a static `fun from(error: E) -> F` that the passed-up failure fits, like Rust's `From`: `Task.count()?` in a `-> Int ! Unavailable` handler. Without either, the error now says which one to add. Rejected: only one of the two; the server answering failures without `status` with a 500. My reading: `from` is looked up only on a non-generic class named as the function's failure, never on a shape, and only one step (no chains of `from`).
    2. **Comparing an optional with a value.** `==` and `!=` take `T?` on either side or both: absent equals only absent, and a present value compares as its `T`.
    3. **`Invalid` from anywhere.** `server.Invalid` has `status` 422 and a `location` field, so a handler or dependency can `fail Invalid("must be 1 or more", field = "page")`; the answer is the same `detail` list a body's problems give. When `location` is not given it is the field's own place (`query`, `path`, `header`, `cookie`) when a parameter has that name, `body` for any other field, and `request` when no field is named. A shape failure (`ApiError`) holding an `Invalid` is answered the same way.
    4. **Every body problem is listed.** The JSON reader reads every field before failing, and `JsonError` has `also: List<JsonError>` for the problems after the first; the server lists all of them.
    5. **Websockets read their request.** A websocket's path may have `{name}` parts, and `on_open` takes parameters read like a route's: path values, query values, `Header<T>`, `Cookie<T>`, `Bearer`, `server.Basic` and `depends(...)`. It runs before the upgrade is answered: when it fails, the client gets that failure's status and JSON instead of a websocket (a 401 from a sign-in dependency, a 422 for a bad query value). A body, a form or `http.Request` cannot be read (an upgrade has no body). `SignedIn<T>` is refused for now: sessions are read by the session middleware, which does not run for websockets (left to the sign-in work, item 87).
    6. **Enums in JSON and columns (decided: name string, tagged object).** An enum whose variants have no fields is written as the variant's name (`"Taken"`); an enum where any variant has fields writes every variant as an object with a `"type"` key (`{"type": "Circle", "radius": 1.5}`, `{"type": "Empty"}`). Reading an unknown name fails with the allowed names (`expected Open, Taken or Done`), so a request body answers 422. A table column may be a (non-generic) enum: it is stored as `TEXT` holding the same JSON text (the bare name for field-less enums), and conditions and updates compare that text. Rejected: names only; always tagged. My readings: a variant class alone (`Shape.Circle`) is written as the enum but cannot be read; `mur migrations make` sees `String` to an enum as a type change, like any other.
    7. **Lists have `+`.** `["header"] + rows` makes a new list; the result's item type is the common one when the two sides differ (`List<Never>` from `[]` included).
    8. **Shape failures in the API docs.** A failure named by a shape is listed as every class of the program that fits it, grouped under each literal status (`404: NotFound`, `409: Conflict`); `Invalid` is listed under the 422 `detail` answer.

    Also fixed on the way: two enums with the same shape shared one runtime class, so a method called through a value could run the other enum's method (`Json.to_string` printing a `Status`); each enum now has its own (the sign-in work fixed the same bug at the same time).

89. **Pages in the browser: WebAssembly and the `browser` module (decided).** Maxime asked on 2026-12-14 to write frontend apps in Murmur, compiled to WebAssembly, designed together one question at a time:
    - **UI model: Elm style** (decided). A state, a pure `view(state) -> Html<Msg>` and a pure `update(state, message) -> Step<State, Msg>`; events become messages (usually an enum), and the page changes only what differs between two views. Rejected: reactive signals and components (they need mutable cells, which Murmur has none of), direct DOM calls only.
    - **JavaScript: only the built-in browser module** (decided), no user-declared JavaScript functions in this version. Rejected: annotated bodiless functions `@js("./chart.js") fun draw(...)` (my pick), a dynamic `js.call(name, values)`.
    - **Effects are commands returned from `update`** (decided): `Step(state, [fetch(url, Msg.Loaded)])`; the page runs them on the browser's event loop and sends what they give back as messages, so `update` stays pure and the program runs on one thread. Rejected: direct calls that pause the WebAssembly (Asyncify, about half again bigger and slower, or JSPI, not in every browser), and Web Worker threads (they need `SharedArrayBuffer`, so special COOP/COEP headers).
    - **What a page can use** (decided): every pure module works; `files`, `system`, `sql`, `server`, `http` and `security` are build-time errors at the import ("not available in the browser"). Rejected: failures at run time, and mapping files to local storage and `http` to fetch.
    - **Tools** (decided): `mur build --target web app.mur` writes `app-web/` (`index.html`, `app.wasm`, `murmur.js`), and `mur dev app.mur` serves it, rebuilds on save and reloads the page. Rejected: the folder without `mur dev`, one self-contained HTML file.
    - **Serving** (decided): both. `Server(frontend = "web/app.mur")` builds the page into the server and serves it at `/` (same origin, shared classes, `mur dev` runs both); a page built on its own is static files any server can serve. Rejected: embedding only (my pick), static only.
    - My readings, told to Maxime and not separately confirmed: messages and commands are typed by the page's message type `M`; `fetch` gives a `Fetched { status, body, problem }` read with `parse<T>`; `page.test()` runs a page without a browser; the page and its script talk in text (events as lines, answers as JSON, see library/browser.mur) through one exported function, so the program holds one closure that answers the next event; a panic unwinds to the page's script, which shows it and keeps the last state; the browser build is the same runtime compiled with clang to `wasm32-wasi` (`-DMURMUR_WEB`, runtime/web.h: no threads, so every block runs its statements in order, which the pool already did when busy), linked against wasi-libc as a reactor, and the page's script supplies the few WASI calls it makes (console, clocks, random bytes).
    - Language changes it needed: a variant with fields written without parentheses is its constructor as a function value (`on_input(Msg.Typed)`); a variant passed for a type parameter stands for its enum (`on_click(Msg.Add)` is an `Attribute<Msg>`, not an `Attribute<Msg.Add>`); a generic call whose type parameter only the place its value goes tells (`div([], [])` among `Html<Msg>` items, `Step(state)` returned as a `Step<Notes, Msg>`) gets it from there; empty lists join lists of any item type. The runtime's `List` keeps its items at the same offset on 32-bit WebAssembly as on 64-bit computers.
    - Found and not fixed: `match` with variant patterns on an optional enum (`Msg?`) fails in code generation (match on `value ?? default` instead); a class's methods cannot be taken from the class as values (`Counter.view`), so `Page` takes plain functions; the entry script cannot be imported, so classes shared by a server and its page live beside the page (`web/shared.mur`).
90. **SVG in pages (built).** Porting Maxime's portfolio site showed that inline SVG icons did not draw: the page's script made every element with `createElement`, which puts `<svg>` and `<path>` in the HTML namespace, where the browser does not draw them. Built on 2026-12-14 as part of that port:
    - The page's script makes `svg` and every element inside it with `createElementNS` in the SVG namespace, also when a later view adds or replaces an element inside a drawing; a `foreignObject`'s children are HTML again. Attribute names keep their case (`viewBox`).
    - The `browser` module gains `svg`, `g`, `defs`, the shapes `path`, `circle`, `ellipse`, `rect`, `line`, `polyline`, `polygon` (attributes only), `svg_text` for SVG's `<text>` (the name `text` already means a text node), and the attributes `view_box`, `d`, `fill`, `stroke`, `stroke_width`, `width`, `height`. Other SVG elements and attributes go through `element` and `attribute`.
    - My reading, not separately confirmed: the page decides the namespace from where an element sits, so `Html` needs no SVG variant and `html_text` writes SVG as it is written in an HTML file.

91. **A page's head (decided).** Porting a site to a page needs its own title, meta tags, fonts, icon and scripts such as the Tailwind CDN, where the build wrote a fixed head. Decided by Maxime on 2026-12-14: **a `Head` value given to `Page`, read when the page is built** (`Page(..., head = Head(title = ..., language = ..., tags = [meta(...), stylesheet(...), script(...)]))`), written into index.html, with commands to change the title and meta tags at run time. Rejected: an HTML file beside the page copied into the head; a head applied by the page's script at run time only (styles would load after the first view, and crawlers and link previews would not see it). My readings:
    - The head must be known at build time: strings (interpolating only such values), `+` of strings or lists, lists, pairs, the `browser` head functions (`Head`, `HeadTag`, `meta`, `meta_property`, `icon`, `stylesheet`, `link`, `script`, `inline_script`, `inline_style`, `head_tag`) and top-level names of the entry script bound to these (src/head.rs). Anything else is a build error that names the expression; type errors are reported first. A program whose pages give different heads is a build error, since one index.html is written.
    - The tags go after the charset and viewport tags and before the page's script, in the order written; an empty title is the program's name; `language` is `<html lang>` (`en` by default); an attribute whose value is `""` is written bare (`crossorigin`); attribute values and the title are escaped; inline script and style text is written as given and may not hold its own end tag.
    - Run time: `title(text)` (already there) and the new `set_meta(name, content)` command, which updates the `<meta>` whose `name` or `property` is `name`, or adds one (`property` for names starting `og:`).
    - `page.test().head_html()` gives the same HTML as the build (library/browser.mur `head_text`, checked against the build by tests/browser.rs).

92. **HTML the program trusts in a page (how the compiler reads the spec).** Porting Maxime's portfolio site needs blog post bodies, written as formatted HTML, shown as HTML; `text` always escapes. My readings, not separately confirmed:
    - `unsafe_html(tag, attributes, markup)` makes an element (with its attributes and events, as usual) whose content is `markup` put in as it is, through the browser's `innerHTML`. It is a new variant `Html.UnsafeHtml { tag, attributes, markup }`. The name says `unsafe` so that the risk shows where it is used: the markup is not escaped or checked, so markup from a visitor or another site is cross-site scripting. The docs warn about it next to the function. Rejected: a `raw`/`trusted_html` name (reads as safe), an `innerHTML` attribute on any element (hides the risk among ordinary attributes), sanitizing in the page (no sanitizer in the browser module, and a partial one gives false confidence).
    - The page and its script send it as `[tag, {attributes}, {"html": markup}]`. The page's diff treats an element with markup and one with children as different kinds (replaced, never patched into each other), sets `innerHTML` again only when the markup changed, and never looks inside it. Events inside the markup send no messages; `html_text` gives the markup unescaped.
    - No markdown-to-`Html` function: a correct CommonMark parser is far from trivial, and the site's posts are HTML already. If posts are ever written in markdown, a `markdown` module turning text into HTML (server side or at build time) fits better than one giving `Html`.
    - Found and fixed on the way: a generic call that a function gives back (`fun body() -> Html<Msg> { unsafe_html("p", [], text) }`) took its type parameter from its arguments only, so an empty list made it an `Html<Never>`; turned into an `Html<Msg>`, its objects kept the other instance, and a `match` on it missed every variant but the last (it ran off the end, here a stack overflow). Such a call now takes its type parameters from the function's return type, as one bound to a declared type already did (`tests/cases/run/generic_call_returned.mur`). Still open: a value that already is an `Html<Never>` keeps its instance when turned into an `Html<Msg>` (`page = unsafe_html("p", [], text)` with no declared type, then `page` given back from a function giving `Html<Msg>`); give such a binding its type (`page: Html<Msg> = ...`) until conversions between shapes copy the objects.

93. **Sending email: the `mail` module (decided).** Porting a portfolio site whose contact form sends email needed SMTP. One choice was Maxime's, on 2026-12-14:
    - **Inside atomic code, the last SMTP step waits for the commit** (decided). `send` connects, signs in and gives the sender, the recipients and the whole message at once, so a refused address, a failed sign-in or a lost connection comes back as a failure where it is called; only the line that ends the data (the `.` that makes the server deliver) is held in the atomic group. The outermost group's commit sends it; a group that fails, or runs again after a conflict, closes the connection without it, and the server drops the message. A server that refuses the message only at that line (a content filter) refuses it after the commit: that is printed to standard error. Rejected: queuing the whole send until the commit (`send` could only say "queued", and every failure would come too late), and sending right away as `http` does (a failed handler would still send, and a handler that runs again would send twice).
    - My readings, not separately confirmed: `Mailer(host, port, security, user, password, timeout, trusted_certificates)` with `mailer.send(Message(...)) -> Unit ! MailError`, so one mailer value is shared by every send; `Security` is `Tls`, `StartTls` (the default, port 587) or `Plain`; the sender field is named `sender`, since `from` is a keyword; `MailError` has `message` and `code: Int?`, the server's reply code. Every send has one target, `#mail`: mail keeps its source order and runs alongside every other effect. A password never goes over a plain connection, except to this machine; certificates are checked against the system's authorities and the host name; a line break in an address, the subject or a header is a failure before anything is sent, so form input cannot add headers or recipients. Bodies are UTF-8 in quoted-printable (both parts in `multipart/alternative` when there is HTML), names and subjects outside ASCII are RFC 2047 encoded words, and non-ASCII addresses need the server's SMTPUTF8. The client is native (runtime/mail.c over the bundled Mbed TLS); `mail` is a build-time error in a page, like `http`.

94. **Date and Instant columns (how the spec is read).** Asked on 2026-12-14 for porting a Django site whose posts and projects have dates. A table field may be a `time.Date` or a `time.Instant`: `DATE` and `TIMESTAMPTZ` in Postgres, `TEXT` in SQLite (`2026-12-14`, and UTC `2026-12-14 09:30:00.250000`, fixed width so text order is time order for years 1 to 9999, and the form SQLite's own `CURRENT_TIMESTAMP` writes). My readings:
    - An instant is kept to the microsecond on both databases, so a value reads back the same from either; the nanoseconds below are dropped (floored).
    - `Date` and `Instant` in a column always mean the `time` module's, imported or not, unless the database has a table of that name; migration files need no import for them.
    - Conditions compare them with `==`, `!=`, `<`, `<=`, `>`, `>=`, and `order_by` sorts them; no date functions in conditions yet (raw SQL for those).
    - Raw SQL: `CURRENT_DATE` is a `Date`, `CURRENT_TIMESTAMP` and `now()` are `Instant`s, SQLite's `date(...)` and `datetime(...)` give optional ones, `CAST(x AS DATE)`, `AS TIMESTAMP` (with or without time zone) and `AS TIMESTAMPTZ` are understood. `CURRENT_TIME` stays text: there is no time-of-day column yet.
    - Postgres connections ask for `DateStyle=ISO, YMD` and `TimeZone=UTC`, and an instant sent to Postgres carries `+00`, so the session's zone never changes a value.
    - JSON writes `Date`, `Time`, `DateTime` and `Instant` as ISO 8601 text (`"2026-12-14T09:30:00Z"`) and reads them back through their `parse`; before, they were objects of their fields (an `Instant` as a number of nanoseconds, which lost precision).
    - `mur migrations make` converts a `Date` or `Instant` column that becomes a `String` with `to_string()`; other changes to or from them are left as `TODO_` values.
    - Many-to-many links (looked at for the same site, not built): a link table with two references works today, and the tags of a page of cards take three queries in all, because reading `link.technology` in a loop is fetched ahead. Missing, for later: an `in` condition on a list of values, and `unique` over two columns to stop duplicate links.

    Fixed on the way: `now()` given straight to a table function or condition (`update(edited = now())`) failed in code generation, which looked up its type by a span that the database code reuses.

95. **Translations: the `i18n` module (decided).** Porting Maxime's portfolio site (English and French, gettext `.po` files from Django) needed translated texts and French dates. Designed one question at a time on 2026-12-14:
    - **How `.po` files get into a program: read at run time** (decided). A server reads its folder (`read_translations("locale", "en")`, Django's `locale/fr/LC_MESSAGES/*.po` or flat `locale/fr.po`); a page fetches its catalog with `fetch`; both give the text to the same pure `parse_po`. Rejected: a general `embed("file")` that puts a file's text in the program at build time (my pick), and both.
    - **How code knows the current language: from the request's headers, through a middleware for the whole app** (decided, in Maxime's words: "passed through the headers of the call, with a middleware to handle it app-wide"). Offered: a translator value passed along (my pick), a global `set_language`, the language as an argument of every call. Built as `languages(supported = [], default = none, cookie = "language", query = "lang")` in `server`, which picks `?lang=` (and sets the cookie so the choice stays), then the cookie, then `Accept-Language`, then the default, and answers with `content-language` and `vary: accept-language, cookie`; handlers and dependencies read `lang: Language` (a `String`) and `t: Translation` (the `Catalog`, from the new `Server(translations = ...)` setting). Without the middleware, or without `translations` for a `Translation`, the handler answers a 500 that says so.
    - **Dates: named styles plus ICU patterns** (decided). `t.date(day)`, `t.date(day, style = "long")`, `t.date(day, "d MMMM y")`, with `time` and `date_time` alike, and `month_name` and `weekday_name`. Rejected: Django's template letters, strftime, names only. English and French are built in (CLDR's names and patterns: full, long, medium, short; times medium and short); other languages use English's until added.
    - My readings, not separately confirmed: the msgids are the keys and a missing translation shows the text as written; `#, fuzzy` and empty translations are left out and `#~` entries are comments, as `msgfmt` does; the header is read even when fuzzy; escapes are `\n`, `\t`, `\"`, `\\` (and `\r`, dropped), others are errors; `msgstr[N]` needs a `msgid_plural` and comes in order; the `Plural-Forms` expression is C over `n` (arithmetic, comparisons, `!`, `&&`, `||`, `? :`), a result outside the forms gives form 0, and a header without it gets the language's usual rule (one form for zh, ja, ko, th, vi, id; `n > 1` for fr; `n != 1` otherwise); `plural` replaces `{n}` and `%(count)d` with the count, and `fill(text, pairs)` replaces `{name}`, `%(name)s` and `%(name)d`; a catalog with no `Language:` takes its folder or file name; `Translations.language("fr-CA")` falls back to `fr`, then to an empty catalog in the default language; Accept-Language is matched by `q` weight, exact tag first, then base language, `*` takes the first, `q=0` refuses. The language picker cookie is readable by the page's script (not `HttpOnly`), so a language menu can show the current choice. `Translations.language` is not `for`, a keyword.
    - Compiler bugs found and fixed on the way, both leaks when leaving early: a failure passed up inside a call's arguments (`f(items, read()?)`) did not release the arguments already evaluated; and a failure passed up inside a block run in parallel (a `match` arm) did not release the value of the block's last statement when it had run alongside.
    - Left out: URL prefixes (`/fr/about`) for the language, which need the router to rewrite paths; languages other than English and French for dates; Django's `{% blocktrans %}`-style template extraction (`mur` has no `makemessages`).

96. **Pages rendered ahead, for search engines and link previews (decided).** The port of Maxime's portfolio found that a page built for the browser is an empty `<div id="app">` to anything that does not run its WebAssembly. Maxime chose on 2026-12-14 to render pages ahead **both at build time and for each request, with one renderer**. Rejected: build time only (data the page fetches, a blog post from a database, would be missing), per request on the server only (pages served as static files would get nothing).
    - My readings, not separately confirmed: the renderer is the page program built natively; run with `MURMUR_PAGE_RENDER=<path>` its `Page.start()` answers one `render` event and prints the head and the view's HTML between marks, then stops. `Page` gets `paths: List<String> = ["/"]`, the paths `mur build --target web` writes (`about/index.html` for `/about`, loading `../murmur.js`); a path with `?`, `#` or `..` is a build error. The `<title>` is the last `title(...)` command seen while rendering.
    - At build time nothing is fetched. On a server with `frontend = ...`, `/` and the page's paths are rendered per request: the renderer's fetches to a path go to the server over loopback (`MURMUR_PAGE_BASE`, certificate checks off only for that loopback address when the server serves HTTPS), each answer goes through `update`, at most 20 fetches, 5 seconds per render; a failed or slow render falls back to the HTML rendered at build time. Renders send no cookies.
    - The rendered page holds its fetches' answers as JSON (`script#murmur-replay`, `<` written `\u003c`); the page's script answers the program's first fetches from it, then clears it, so the program reaches the same state without asking again. `mur dev` skips rendering ahead.
    - With the page's head (item 91): the rendered head is the page's `Head` with the title of the last `title(...)` and the `<meta>` tags of `set_meta(...)` seen while rendering (a tag of the same name or property is replaced), so link previews get per-page titles and descriptions. The render event also carries the path, for routing to use.

97. **Pages and links: URL routing for pages (decided).** Porting Maxime's portfolio site showed that a page lived only at `/`: no URL per page, no Back button, and a shared link to a post could not open on it. Maxime asked on 2026-12-14 for routing, designed one question at a time:
    - **Declaring routes: annotations, the server's syntax** (decided). `app = Page(state, view, update)`, then `@app.route("/blog/{slug}") fun post(blog: Blog, slug: String) -> Html<Msg>` for each URL, gathered by the compiler like `@app.get` on a server, so both sides are written the same way. Maxime first asked why `@app.get` was not enough: a server's routes answer HTTP requests, while a page changes its URL in the browser without asking the server. Rejected: a route enum with a table of paths (my pick: typed both ways, plain data), hand-written `parse` and `to_url` functions.
    - **Links: both** (decided). Plain `a([href("/blog/hello")])` links to the page's own URLs change the page without loading it, and `url_for(post, slug = "hello")` gives a route's URL checked when the program is built (a function that is no route, an unknown name or a missing `{name}` is an error). Rejected: plain links only (typos found at run time), checked links only (plain links loading the whole page).
    - **Loading what a URL needs: a message to `update`** (decided). `Page(..., opened = Msg.Opened)`: `update` gets `Opened(at: Location)` when the page starts and at each change of URL (a link, `go`, Back, Forward), and gives fetch commands as for any message. Rejected: a loader function per route (`@app.opened(path)`) returning a `Step`.
    - My readings, not separately confirmed: a view's parameters after the state are its path's `{name}` values, then the query, as on a server (`String`, `Int`, `Float`, `Bool`; query values may be optional or defaulted; no lists); a value that does not fit its type, or a URL no route matches, shows the `view` given to `Page`, which is the not-found view of a page with routes; `Location` has `path`, `query`, `fragment`, the matching `route` as written and its `params`; commands `go(url)`, `replace(url)` (no history entry) and `back()`; `link_to(url, children)` is `a([href(url)], children)` (`link` was already the head's `<link>`); links with a `target`, a `download` attribute, a modifier key or another origin load as usual, a `#fragment` of the same page scrolls, and a new page scrolls to the top or its fragment; a page with `opened` and no routes handles every URL itself; a page with routes loads `/murmur.js` and `/app.wasm` from the root and its build writes `404.html` (static hosts and `mur dev` answer unknown paths with it); a server with the page built in answers a browser's GET (accepting `text/html`) that its own routes answered 404 with the page: 200 at a page route's path, 404 elsewhere (the server's routes always come first, and `fetch` and API clients get the server's own answers). The route paths are kept in the program (`#routes`, never served) so that a server can render them ahead (item 90's work).
    - Not done: a route's view cannot take part of a path with `/` in it (`/docs/{rest...}`); `Location.route` compared with text needs `\{` in Murmur strings (`"/blog/\{slug}"`), so matching on `at.params` reads better; a server matches paths after percent-decoding them, so a deep link with an encoded `/` in a value gets a 404 status (the page still shows the right view).

98. **Norwegian dates, and dates for any language (how the spec is read).** Maxime's site may bring its Norwegian version back, so the `i18n` module (item 95) gets Norwegian, and adding a language no longer means editing a `match`. My readings, not separately confirmed:
    - Norwegian Bokmål (`nb`) and Nynorsk (`nn`) are both built in, with CLDR's names and patterns (`mandag 14. desember 2026`, `14. des. 2026`, `14.12.2026`, `HH:mm`; Nynorsk says `måndag`, `tysdag`, `laurdag`, short days `må.`, `ty.`, and `f.m.`/`e.m.`). `no`, the code for Norwegian as a whole that many browsers send, reads as Bokmål. A date and a time are joined with a comma in both (CLDR's medium and short join; its Nynorsk long join `'kl'.` is left out, since the module has one join per language).
    - Norwegian plurals are `n != 1`, the rule a catalog with no `Plural-Forms` already got; the documentation now says so.
    - Each built-in language is a function giving its `DateNames` (`english_dates`, `french_dates`, `bokmal_dates`, `nynorsk_dates`), and `date_names(code)` maps codes to them; `names_for` tries the full code, then the base language, then English. `date_languages()` lists the codes.
    - A program can bring a language the module lacks without changing it: `Catalog.with_dates(names)`, and `Translations.with_dates(language, names)` for every catalog of a language and its regional variants (what `languages()` handlers get). A program's names win over the built-in ones. `Catalog` has a new field `dates: DateNames? = none`, kept by `merged`.

99. **Upload validation: file kinds, limits and the media folder (decided).** The admin for Maxime's site needs safe image uploads, and `Upload` (item 87) trusted the client's media type. Designed one question at a time on 2026-12-15:
    - **Declaring what a field takes: file kind types plus `validate`** (decided). A field of the class `Image` takes only a picture, checked by its bytes; size and dimension limits go in the class's `validate`: `self.photo.limit(max_size = megabytes(2), max_width = 4000)!`. Rejected: field annotations (`@accept(...) photo: Upload`, new syntax), rules only in `validate` (the admin could not see that a field is an image), server-wide settings only (no per-field limits).
    - **Limits when a field states none: safe defaults, changeable** (decided). Every file of a form is at most 10 MB (`Server(upload_limit = ...)`) and every `Image` at most 40 million pixels (`image_pixels`), against images made to fill memory when decoded. Rejected: no defaults (only `body_limit`), strict defaults that only `validate` can lower.
    - **Storing: a media folder, random names** (decided). `Server(media = "media")` names the folder, served at `/media/`; `upload.store("photos")` saves `photos/<random>.<kind>` there and gives that path for the database. Rejected: `store(folder)` without serving, `save(path)` plus a safe name only.
    - **Other kinds: `Image`, and `Upload` with `only`** (decided). `Image` takes PNG, JPEG, GIF, WebP and AVIF, never SVG (it can hold scripts); any other file is an `Upload` whose `kind` comes from its bytes, narrowed in `validate` with `self.file.only(["pdf", "zip"])!`. Rejected: a type per kind (`Pdf`, `Video`...), `Image` only.
    - **Metadata: files kept as sent** (decided). A photo's EXIF data, GPS position included, is stored as it came. Rejected: removing the location (my pick) or all metadata.
    - My readings, not separately confirmed: `kind` is one of `png`, `jpeg`, `gif`, `webp`, `avif`, `heic`, `bmp`, `svg`, `pdf`, `zip`, `gz`, `mp4`, `mov`, `m4a`, `webm`, `mkv`, `mp3`, `wav`, `ogg`, `flac`, `txt` (UTF-8 text without control characters), or `""`; `media_type` is the one of the kind, no longer the client's (`application/octet-stream` for `""`); width and height come from the file's header (PNG IHDR, JPEG frame, GIF screen, WebP VP8/VP8L/VP8X, the largest AVIF `ispe`), without decoding; the files' problems (size, kind, pixels) are listed before the form's own, all in one 422; `only` and `limit` name the field the file came in; `megabytes(n)` and `kilobytes(n)` give sizes, since a library file has no top-level constants; the stored name is 18 random bytes in base64url plus the kind as extension (`bin` for `""`); a `store` folder with `..`, `\`, `:` or a leading `/` is a `FileError`, as is `store` with `media = ""`; `safe_name()` keeps the last part of the client's name, letters, digits, `.`, `-`, `_`, no leading dot, at most 100 characters, `file` when nothing is left; every static file is served with `x-content-type-options: nosniff`, and SVG files with a content security policy that runs no script; in OpenAPI an `Image` is a binary string with `contentMediaType: image/*`.
    - Not done: resizing or thumbnails (Murmur decodes no images). `store` writes with `create_folder` and `write_file`, so an atomic handler that fails later leaves no stored file.

100. **`!` passes failures up; `?` is only about absence (decided).** Maxime proposed on 2026-12-15 that the postfix operator sending a failure to the caller become `!`, so that `?` only ever concerns `none` and each symbol matches its type (`T?`, `T ! E`). Decided one question at a time:
    - **Old `?` on a failure: a hard error with a fix** (decided), not a deprecation warning. `value?` on a `T ! E`, and `value!` on a `T?`, are compile errors that name the right operator; the diagnostic carries the replacement, which `mur fix` and the editor's quick fix apply. `!` after a value never means "surely present" as in Kotlin, Swift or TypeScript, and the error for `!` on a `T?` says so.
    - **Keep the two apart everywhere; both at once is written out** (decided: "keep them separate for real, and make it explicit when we want both behaviours at once"). Blocks: `value? { }` (presence), `value! { }` (success), `value!? { }` (success with a value, on a `T? ! E`). Choices: `value ? a : b`, `value ! a : b`, `value !? a : b`. Pass up: `value?`, `value!`, `value!?` (the failure, then `none`). Each `else` takes no binding; the error is read with `match`. `T? ! E` is the only nesting (`(T ! E)?` is already refused), so `!?` is the only order.
    - **`??` only for `none`** (decided). A fallback for a failure would hide which failure happened, and Maxime does not want it to become the way errors are handled, so `value ?? fallback` on a `T ! E` is an error pointing to `match`, `value! { } else { }`, `value ! a : b` or `!`. No `!!`. `items[i] ?? d` becomes `items.get(i) ?? d`.
    - My readings, not separately confirmed: a postfix `!` must touch the value (`x!`), a choice's `!` has a space before it (`x ! a : b`), and a `!` before a value is "not" (`!ready`), so `!=`, `!x` and `a && !b` keep their meaning; `x!=y` is still "not equal". `x! {` outside an `if`/`match`/`for` head is a success block; in a head, `if parsed! {` passes the failure up as before. A `T? ! E` function may leave with `none` through `?`.
    - Migration: `mur fix <files or folders>` checks each `.mur` file (and the murmur blocks of `.md` files) and applies the fixes until none is left: `?` to `!`, block and choice operators, and `??` on failures to `items.get(i) ?? d`, `x ! x : d` for a name, or a `match` with a `Failure(_)` arm otherwise (formatted when the file was). It needs the types, because `?` on an optional stays `?`, so it is not a text search. Branches written before this change run `mur fix` once after merging main.

101. **HTML elements and forms read into a class (decided).** Porting Maxime's portfolio site, and the admin pages to come, needed `img`, `nav`, `section`, `footer`, `textarea`, `select` and the other common elements, which took `element(...)`. Built on 2026-12-15:
    - **Forms: fields read into a class** (decided by Maxime). `form([on_submit_form(Msg.Saved, invalid = Msg.Invalid)], [...])` with `Saved { signup: Signup }`: when the form is sent, its named fields fill a `Signup` the way a server's `Form<T>` reads a posted form, and `invalid` gets `List<FormProblem>` (field, message) when one is missing or does not fit. The message (a variant holding one value, or a function taking one) names the class, so the compiler writes a reader for it and reports a class a form cannot fill when the program is built. Rejected: per-field messages only (`on_input` for every field, as before); a `FormValues` of texts by name (my pick: no compiler work, but every field converted by hand).
    - My readings, not separately confirmed: helpers for `main`, `header`, `footer`, `nav`, `section`, `article`, `aside`, `h4`-`h6`, `strong`, `em`, `small`, `code`, `pre`, `blockquote`, `figure`, `figcaption`, `dl`/`dt`/`dd`, `picture`, `video`, `audio`, `iframe`, `textarea`, `select`, `option`, `optgroup`, `fieldset`, `legend`, table elements, and childless `img`, `source`, `br`, `hr`; attributes named as in HTML except where Murmur already uses the word: `label_for` (`for`), `kind` (`type`, as before), `tooltip` (`title`, the command); numbers for `rows`, `cols`, `max_length`, `colspan`, `rowspan`, `tab_index`; `aria(name, value)` and `data(name, value)`. A form field's kinds: texts, numbers, `Bool` (a checkbox, false when not ticked), `time.Date`/`time.Instant`, enums without fields, lists of them; an empty field leaves an optional or defaulted field out; without `invalid`, a form that cannot be read stops the page (as a panic). A select's `value` picks its option (set again after the options are made), a textarea's `value` is its text, and both are rendered that way ahead of time. `PageTest.submit(fields)` sends the view's first such form. The page's script sends a submit's fields as `[name, value]` pairs, as the browser would send them.
    - Not done: a class's `validate` method is not run in the browser (it fails with `server.Invalid`, which pages cannot import); file inputs are left out of the fields (no bytes in the page); per-field messages still need one `on_input` each.

102. **Many-to-many relations (decided).** Porting Maxime's portfolio site (projects with technologies and features, posts with technologies) and the admin generator built on it needed relations between rows of two tables both ways. Designed one question at a time on 2026-12-15:
    - **Declaring them: a list field, with an optional `through` table** (decided). `technologies: List<Technology>` in table `Project` makes a link table for the relation; `technologies: List<Technology> through Role` uses a declared table instead, whose other columns are given to `add`. Rejected: a made link table only (no data on a link), and the link table always written by hand.
    - **Reading them: a query, as Django does** (decided). `project.technologies` is a query of the related rows (`.all()`, `.filter(...)`, `.count()`...) that also changes the links: `add`, `remove`, `set`, `clear`. Rejected: the fetched list, as `order.user` is, with generated functions such as `add_technology`; and both.
    - **The other side: only when named** (decided). `technologies: List<Technology> back projects` gives `technology.projects`. Rejected: a name made by adding an `s`, and no other side.
    - **Conditions: followed like a reference** (decided). `Project.filter(Project.technologies.name == "Rust")`: some technology is named Rust. Rejected: `Project.technologies.any(condition)` with `contains(row)` (my pick), and both forms.
    - **Several conditions through one relation: about the same related row within one `filter`** (decided), as Django does; in two `filter` calls, each may be about another row. Rejected: each comparison on its own.
    - My readings, told Maxime and not separately confirmed: the made link table is `<table>_<relation>` (`project_technologies`; I had first said `project_technology`, which two relations to the same table could not share) with `project_id` and `technology_id` (`from_person_id` and `to_person_id` for a table with itself), both `on delete cascade`, the pair unique; `add` of a link already there does nothing (with `through` too, checked by the statement); the related rows come in the order they were linked unless `order_by` says otherwise; a `for` loop reading `row.relation.all()` (or `first`, `count`, `exists`) on its row reads one query made before the loop, dropped if the loop writes either table; the missing `in` condition is `values.contains(Table.column)`, an empty list matching nothing; `mur migrations make` writes a relation as `add Project.technologies: List<Technology>`, and the link table is made, renamed (with the table or the relation, keeping its links) and dropped with it.
    - Also: `set(rows)` leaves the links of exactly those rows, keeping those already there with their `through` columns, and is not given when a `through` table has required columns; `Project.technologies == none` gives the rows with no link; `exclude(...)` gives the rows with no matching related row. A relation reached after a reference (`Order.user.groups.name`) is "some related row" for that comparison alone.
    - Fixed on the way: `query.get()`, documented as giving a query's only row, did not compile (the generated method had another name).
    - Not done: sorting by a relation's rows, relations in `update` values, and `contains` on enum columns.

103. **Translated columns: `Translated<T>` (decided).** Porting Maxime's portfolio site, whose Django models mark some fields translated with modeltranslation (English and French), needed a column with a value per language. Designed one question at a time on 2026-12-15:
    - **Declared as a type, `title: Translated<String>`, with the languages listed once on the database, the default first** (decided). Rejected: a `translated` word after the type, like `unique` (my pick); a list of languages on each field. My reading: the list is a member of the block, `languages ["en", "fr"]`, like `migrate on open`.
    - **Stored in a translation table per table** (decided): `post_translation` with `id`, `row_id` (deleted with its row), `language` and one nullable column per translated column, `row_id` and `language` unique together. Rejected: a column per language (`title_en`, my pick); one JSON column.
    - **Rows hold every language, and a query can ask for one** (decided, both): `post.title.in(lang)` on any row, every language read in one more query per list of rows (never one per row, also for rows fetched ahead through references), and `Post.language(lang)` (or `query.language(lang)`) reading only that language and the default one. Rejected: either alone.
    - **A missing language falls back to the default one** (decided): the default language's value is required for each translated column whose `T` is not optional, `in` gives a `T`, and `exactly(lang)` gives a `T?` with no fallback. Rejected: `in` giving `T?`; a chain of fallbacks on the database.
    - **Writes take a plain value or several languages** (decided, both): a plain value where a `Translated<T>` is expected is the default language's (`Post.create(title = "Hello")`), `Translated(Map("en" -> ..., "fr" -> ...))` gives several, and `post.translate("fr", title = "Bonjour")` writes one language of a row. `with(...).save()` writes the languages the row holds and keeps the others.
    - **Conditions and order name the language** (decided): `Post.title.in(lang) == ...`, `.contains(...)`, `order_by(Post.title.in(lang))`, through references too, with the same fallback computed by the database; a translated column without `in` there is an error. Rejected: the query's language for bare columns; both.
    - **JSON depends on the fetch** (decided): a row read with `.language(lang)` writes that language's value alone (`"title": "Bonjour"`), a row with every language writes an object by code. Rejected: always the object (my pick); choosing at `to_json`.
    - **A column that becomes translated keeps its text as the default language's** (decided): `mur migrations make` writes the new column, a `data` step copying the values into the translation table in SQL, then drops the old column and renames the new one, as for any change of type. Rejected: dropping and adding; refusing the change.
    - My readings, not separately confirmed: `T` is `Int`, `Float`, `String`, `Bool`, `Date` or `Instant`, maybe optional (`Translated<String?>`); a translated column cannot be unique, have a default or a delete action; the language list is not part of migrations (adding one needs none); the way back (no longer translated) copies the default language's values; a new required translated column on a table with rows gets a `TODO_` value in its `data` step; `create` takes translated columns after the others; a language the database does not list fails with a `SqlError`, and in an `order_by` it reads as the default; `update` on a query cannot set a translated column; `in` may be a method's name (after `.` and `fun`), though it stays a keyword elsewhere; `with` being built into every class, a value is changed with `with_language(lang, value)`. `Translated` and its helpers live in the `sql` module. A value made by the program stands for the default language under the key `""` until it is written.
    - Left out: translated enums and references, and removing one language of a row (raw SQL can).

104. **The admin: pages that edit a database (decided).** Maxime's portfolio site was edited through Django's admin, and he asked on 2026-12-15 for an admin that "should represent data from the database automatically, but allow customization. It should feel modern and fast by default." Designed one question at a time:
    - **Mounting: a server setting** (decided). `Server(admin = Admin(Blog))` serves the page and its API at `/admin`, every table included. Rejected: an admin app value mounted on the server, generated source files to edit (a scaffold).
    - **Changing a table's admin: an annotated class per table** (decided), as Django's `ModelAdmin`: `@admin.table(Post) class PostAdmin { columns: List<String> = [...]; fun validate(post: Post) -> Post ! Invalid { ... } }`, in any file. Rejected: settings inside `Admin(...)` (my pick), hints in the `database` block.
    - **Signing in: the admin's own accounts** (decided): an `AdminUser` table added to the database (Argon2id hashes), `mur admin user add app.mur name`, and the admin's own sign-in page, over the server's `sessions(...)`. Rejected: a check function of the program's, the program's own signed-in class with an `allow` function.
    - **How far it can be changed: settings plus view code** (decided): `view_<column>(row) -> Html<Message>` and `view_panel(row)` methods run in the browser, compiled into the admin's page, so they may only use what a page can (the database is a build error there). Rejected: settings only (my pick).
    - **Editing: a list with a side panel** (decided): a click on a row opens its form beside the list, the search runs as you type, `Ctrl+K` jumps to any table or row. Rejected: a spreadsheet grid, a list and a separate form page.
    - **Look: Tailwind classes** (decided), from Tailwind's CDN when the page opens, like Maxime's site. Rejected: a built-in design with its own stylesheet (my pick), a built-in design only.
    - **Permissions: every account may do everything** (decided); `can_view`, `can_edit` and `can_delete(by: Administrator, row) -> Bool` methods narrow it per table and row. Rejected: per-table permissions with superusers.
    - My readings, not separately confirmed: the admin's API is Murmur code the compiler writes (routes under `/admin/api`, left out of `/openapi.json` with a new `docs = false` route setting); the page is a browser page built with the server and served at `/admin`, keeping its state in the address (`?table=post&search=...&id=7`); 50 rows to a page (`per_page`), the first five columns, sorting by a click on a column, searching the non-optional text columns, filters for `Bool`, enum, reference, `Date` and `Instant` columns (date ranges); a row's name from `label(row)`, else its first text column, else `Post 7`; actions are `action_<name>(rows: List<Row>) -> String ! Invalid` methods on the rows picked; mistakes answer `{"message", "field", "code"}`.
    - Uploads, with item 99: `widgets` `file` and `image` on text columns; the form posts the chosen file at once to `/admin/api/<table>/files/<column>` (the browser module's new `upload(url, input, done)` command sends a file input's file as a form), stored with `store("<table>")`, and the path goes in the row when it is saved. Files left unused are not deleted.
    - Many-to-many relations, with item 102: a relation is a field of the form (linked rows as chips, a search box offering the others), sent as a list of ids and saved with `set`; rows answered one at a time carry their links (`many`), lists do not (a query per row). Relations `through` a declared table are edited through that table; made link tables are not listed.
    - Translated columns, with item 103: a box per language in the form, the default first; lists, search, sort and a row's default name use the default language (`Post.title.in("en")`); the API takes an object of languages, the ones left out kept. Translation tables are not listed.
105. **Changing maps and sets in place (how the compiler reads the spec's Memory section).** The Python comparison (PR 67) found counting words in a `Map` 4.8x slower than Python: every `with` copied a path of the tree and compared the string keys through a call to `memcmp`. Item 76's in-place reuse now covers maps and sets too:
    - `map.with(key, value)`, `map.without(key)`, `set.with(item)` and `set.without(item)` hand the receiver's reference to the runtime when the receiver is a binding read for the last time (item 76's rule) or a temporary (`Map("a" -> 1).with("b", 2).with("c", 3)`; `List.append` now takes temporaries too). When the map's count is 1 the runtime changes the tree in place: going down from the root, a node whose count is 1 is changed as it is, and a node another map shares is copied first, so a tree sharing nodes with another map is never changed under it. Rotations happen in place on the way back up. Otherwise it copies as before. `Map(...)` literals, `with_all`, `union`, `intersection`, `difference` and `to_map`/`to_set` build their result this way too. Nothing a program can observe changes, and the checker is untouched.
    - The receiver of a method call is now its binding's last read even when the arguments read the same name (`counts.with(key, (counts.get(key) ?? 0) + 1)`): the arguments are evaluated, owned, before the method runs, and none of them takes the binding.
    - Keys compare without a call for `String` and `Int`: strings 8 bytes at a time (byte order, as before, so maps keep their key order), which also speeds up `sorted` on strings.
    - Measured (benchmarks/versus_python/maps, one thread): 1.0 s before, 0.33 s after; Python 0.19 s. What is left is walking the tree (`get` and `with` each go about 15 levels deep for 20,000 keys); a hash map would lose key order, which the spec keeps.
    - Not covered yet: statements that run as tasks of a block (they borrow their inputs), loops, `with` on classes, strings.
106. **SQLite reads and large JSON bodies (how the runtime reads the spec, nothing observable changes).** Found by `benchmarks/versus_python/` (PR 67), then:
    - A `map` whose function has effects compares the targets of each pair of items before they run (item 79), so that two items acting on the same file wait for each other. Two targets conflict only when one of them is written, so when the compiler found no target an item may write (reads of tables, files or URLs: no key in the table it passes to `murmur_list_map_keyed` writes), the items now run at once with no comparison. 20,000 reads by key compared 200 million pairs, 43% of the benchmark's time. A `map` whose items may write still compares every pair, and anything the compiler cannot follow still runs the items in order, as before. `MURMUR_STATS` prints the pairs compared (`item pairs compared`).
    - The JSON reader (the `json` module, also behind a handler's `body: T`) found runs of white space, plain string characters and number characters natively (`run_end`, `run_text`). Item 108 replaced that reader with a native tokenizer; tests/cases/run/json_runs.mur, which gives the same output as the reader from before both changes, still covers it.
    - `characters()` counts the characters first and makes its list once at that size, where it grew the list by doubling (20 copies for a megabyte of text).
107. **Page status, redirects, and static builds with content (decided).** GitHub issue 65, found while planning the port of Maxime's portfolio and blog: a route with values (`/blog/{slug}`) rendered by a server answered 200 for a post that does not exist (a "soft 404"), a render ending in `go`/`replace` could not be a redirect, and `mur build --target web` rendered such routes only for paths written in `paths`, without their content. Built on 2026-12-15, both in one change:
    - `status(code)`, a new command: the HTTP status of the page's HTML when a server or the build renders it; nothing in the browser. The last one a render sets wins; a path no route matches stays a 404 without it.
    - A render whose last `go` or `replace` goes to another URL is a redirect there (`location` header): 302, or the `status(...)` given when it is 301, 302, 303, 307 or 308. Static files cannot redirect, so the build writes a page that sends the browser on (`<meta http-equiv="refresh">`, canonical link).
    - Where a static build fetches from, decided by Maxime: both, one per build: `--api <url>` (a running server or any API) or `--data <folder>` (files by path: `/api/posts/hello` is `hello`, `hello.json` or `hello/index.json`, served to the renderer on a local port). Rejected: only one of the two.
    - Where data-driven paths come from, decided by Maxime: `Page(..., paths_from = ["/api/paths"])`, URLs fetched from the same source, each answering a JSON array of paths. Rejected: a `values` URL on the route filling `{name}` from each item; a `--paths` file on the command line. A server's frontend ignores `paths_from` (it renders every route per request); a static build with it and no source is an error.
    - With a source the build is strict: a `paths_from` answer that is not a JSON array of strings, a fetch with no answer or a status of 400 or more, or a page setting a status of 400 or more is a build error naming the path and the fetch.
    - The renderer's answer starts with one line: the head's line count, the status (0 for none) and the redirect's URL.
    - After Maxime's review of PR 71: a render in which a fetch answered 404 and no `status(...)` was set answers 404 (no soft 404 when the page forgets; `status(200)` keeps a 200). Static redirects also go in a `_redirects` file (Netlify, Cloudflare Pages); `--site <url>` makes their canonical links absolute; a redirect to a path the build does not hold is a warning. `--copy-data` copies the data folder into the site (`.json` files also without the extension); without it the build notes that the pages fetched files the site will not have. Status lines name every standard code (others get their class's name).

108. **JSON and text work (how the runtime reads the spec, nothing observable changes).** Found by `benchmarks/versus_python/` (PR 67), where reading and writing JSON took 2.3 times Python's time and text work 1.3 times. Every result, and every message about text that is not JSON, stays the same: the new code reads characters the way `String.characters` splits them and compares them as the Murmur code did (checked by running the old and the new compiler on 176 valid and broken JSON texts, `tests/cases/run/json_reading_writing.mur`, and the old and new `Float` text on 6 million numbers).
    - `parse` splits the text into tokens natively (`json_tokens`, private to the `json` module), with string escapes decoded and numbers checked against JSON's grammar; the Murmur reader then goes through tokens instead of a list of characters. Short strings that repeat in one text (an object's keys, mostly) are made once and shared. Where the text stops being JSON the tokens end with the message the reader gives; character positions are looked for only when a message needs one (`json_token_position`).
    - `to_json` writes text directly: the functions the compiler writes for each type give the value's JSON text, made with one interpolated string per object (keys quoted at compile time), instead of a `Json` value written afterwards. Strings are quoted and escaped natively (`json_quoted`). A class's fields gather their problems only when one failed.
    - Text: `contains`, `index_of`, `replace` and `split` look for the first byte with `memchr` before comparing; `uppercase` and `lowercase` map ASCII text byte by byte; an `Int` becomes text without `printf`; a `Float` finds its shortest digits with a guess checked against the digit counts just above and below it (falling back to trying each count); an interpolated string of three parts or more is joined by one call that sizes it once.
    - Measured (benchmarks/versus_python, median of 7): json_data 1.81 s before, 0.62 s after on one thread (0.52 s on four); Python 0.78 s. strings 0.28 s before, 0.19 s after on one thread; Python 0.16 s. What is left for text is allocating and freeing one object per string (malloc and the reference count), the same work Python does with a faster allocator.
109. **Scheduling many small tasks (how the runtime runs the spec, nothing observable changes).** Recursion with two independent calls a level (`tree` in `benchmarks/small_tasks.mur`) ran only 1.9 times faster on 4 threads than on one, and burned twice the CPU. A profile showed a third of the time in one load: every block reads its profile (how much it gained from the pool before) to choose between the pool and running in order, and every thread wrote that profile back each time it timed a run, so with every call of a recursion running the same block, its cache line bounced between cores. Built on 2026-12-15:
    - A profile is written only when that changes a decision: its first four runs are counted, and its average moves only by steps of more than a sixteenth of it (and, for blocks, of a sixteenth of the 20 µs line), or when it crosses the line between the pool and running in order.
    - A block run in order times its nodes one run in 256 instead of one in 64 (`clock_gettime` was 5% of the recursion).
    - `map`/`filter` batches over pure functions record the work of their calls, not the time they took: on the pool the calls overlap and looked shorter. Measured that way, a batch goes to the pool from 80 µs of work (four times a block's line): a `for` over a range calling a 25 ns function (1,024 calls a batch) ran slower on the pool than alone.
    - Tried and dropped, no change beyond noise: the spin count before a thread sleeps (0 to 16,000), and fewer, larger chunks per batch.
    - Measured (median of 9, 4-core container): `tree(24)` 0.147 s before, 0.087 s after on 4 threads (0.28 s on one), CPU 0.56 s to 0.33 s; `small_tasks` 0.089 s to 0.067 s. Every other benchmark in `benchmarks/` and `benchmarks/versus_python/` stayed within noise. `versus_python/recursion` does not use the pool at all: `fibonacci(n - 1) + fibonacci(n - 2)` is one statement, and the compiler splits statements, not the parts of an expression.
