# Absence and failure

**Decision:** there is no `null` and there are no exceptions. A value that may be missing is a `T?`, either a `T` or `none`. A value that may have failed is a `T ! E`, either a `T` or a failure carrying an `E`. Neither has a wrapper in code: a present value is just the value. (Decided 2026-12-11.)

## Why not null

`null` is a value that fits every type, so every value may secretly be missing, and the type system cannot help. The requirement was that null be *the absence of a value*, as in Rust's `Option`: absence has to show in the type, and the compiler makes the code handle it before using the value.

## Why not exceptions

Exceptions are invisible in a function's type, they jump over code, and they are easy to forget to catch. With [implicit concurrency](concurrency.md) they would be worse: an exception thrown by a statement running on another thread has no obvious place to go. Failures as values, like Rust's `Result`, keep errors in the type and in the normal flow of data, where the dependency graph already knows what to do with them.

## Why no wrappers

Rust's `Option` and `Result` are safe but wordy: `Some(x)`, `Ok(x)`, `Err(e)`, `if let Some(user) = maybe`, `.unwrap_or(...)`. The goal was to feel nicer than Rust, so Destrier keeps the safety and hides the wrappers (decided 2026-12-11):

| Rust | Destrier |
| --- | --- |
| `Option<User>` | `User?` |
| `Result<Int, String>` | `Int ! String` |
| `Some(user)` / `Ok(value)` | `user` / `value` |
| `None` | `none`, or an `if` without `else` |
| `return Err(error)` | `fail error` |
| `if let Some(user) = maybe { }` | `maybe? { }` |
| `maybe.unwrap_or(guest)` | `maybe ?? guest` |
| `let Some(x) = maybe else { return Err(e) };` | `x = maybe ?? fail e` |
| `match maybe { Some(u) => a, None => b }` | `maybe ? a : b` |

Each kind has the same tools, spelled with its own symbol (decided 2026-12-15): `?` for absence and `!` for failure. `value?` passes `none` up and `value!` a failure; `value? { }` and `value! { }` run a block when there is a value; `value ? a : b` and `value ! a : b` choose. For a `T? ! E`, both at once is written `value!?`, `value!? { }` and `value !? a : b`. `match` reads a failure with a `Failure(error)` pattern. `??` gives a fallback for `none` only: a fallback for a failure would hide which failure happened, and Maxime did not want it to become the way errors are handled (decided 2026-12-15). The type checker narrows names, so after `if user is none { return 0 }`, `user` is a plain `User`; paths of fields narrow the same way (decided 2026-12-14), since nothing can change between two reads.

`if` without `else` gives a `T?` (decided 2026-12-11), which makes "the value or nothing" short to write.

## Ignoring a failure is an error

A statement whose value can fail, and a binding holding a `T ! E` that is never read, are compile errors. The fix is always one of `!`, `match` or `value! { } else { }`, and the message says so. A failure can therefore never be dropped by accident, which is the most common way exceptions and error codes go wrong.

## Panics mean bugs

Panics stay, but only for bugs and exhausted resources. They cannot be caught, print `panic:` and exit with code 101, like Rust. A review on 2026-12-12 went through every panic and turned the ones a correct program could meet into failures:

- **List and map indexing**: `items[5]` is a `T ! IndexError`, `map[key]` a `V ! KeyError`. The rule: getting an item from a container gives the item or a failure. `items.get(5)` gives a `T?` when the reason does not matter.
- **`Int` overflow**: first decided as wrap-around, then changed the same day: an `Int` never wraps. It grows into a big integer when it needs to. Rejected: a panic with `checked_add`-style methods, and making every operator fallible. The cost was measured at about 1.4 times slower on tight integer code.
- **Division by zero**: `Int` `/` and `%` give `Int ! DivisionByZero`, except when the divisor is a nonzero literal (`n / 2`), which cannot fail. Rejected: a panic with a `checked_divide` method, and giving 0.
- **`Float.to_int()`** gives `Int ! FloatError` for infinity and NaN instead of 0.

What still panics: `panic(message)`, running out of memory, recursion deeper than the stack, and an atomic block that cannot move a staged file into place at the very end.

## Many values, first failure wins

Two ways to handle a list of possible failures were both kept (decided 2026-12-14): a `for` expression consumed at once with `.to_list()` may use `!`, and `all_or_failure()` turns a `List<T ! E>` into a `List<T> ! E`.

## Not yet: optional chaining

`a.get(1)?.name` giving a `String?` (as in Swift or TypeScript) was left out for now (2026-12-14), because `?.` already means "pass the absence up, then read the field", and having one spelling mean two things would be confusing.

## Why `!` and not `?` for failures

Until 2026-12-15, `?` passed both absence and failure up, as Rust's `?` does for `Option` and `Result`. Maxime chose to split them so each symbol says what can happen, matching the types: `T?` uses `?`, `T ! E` uses `!`. Rejected: keeping one operator (a reader cannot tell from `x?` whether the line can fail), and a deprecation period for the old `?` (no outside code exists yet, and `dst fix` converts everything with the types in hand).
