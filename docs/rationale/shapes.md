# Types are shapes

**Decision:** a type is a shape: the fields and methods a value must have. Any value with those members fits, whatever class made it. Shapes are checked when the program is compiled, and named with `type`. A class name used as a type means its shape too. (Decided 2026-12-11.)

## Why structural

The starting requirement was "strong duck typing": no nominal types, only what a function needs from its argument. Structural typing is the static version of duck typing. A function asking for `{ name: String }` accepts a `User`, a `Dog` and a `City` without any of them declaring that they implement something, and without the function's author knowing they exist.

It also fits a language without inheritance ([Objects without inheritance](objects.md)): shapes do the job interfaces do elsewhere, without the declarations.

## Why checked at compile time

Duck typing at run time finds a missing method when the program reaches it. In Destrier that could be halfway through work running on eight threads. Checking shapes when compiling means a program that compiles has every member it uses, and the error says exactly what is missing (`Int` has no field `name`).

The target was "like TypeScript, but better". The type system is deliberately stricter than TypeScript's:

- no `any` or `unknown` escape hatch, no casts or type assertions;
- no `null` or `undefined`: a missing value is `none`, and only a `T?` can hold it;
- `match` must cover every case;
- function parameter types are checked soundly (no bivariance loophole);
- ignoring a possible failure is a compile error.

## No truthiness

An `if` condition must be a `Bool`, or a value with a `to_bool()` method. There is no inferred truthiness: an empty string, `0` or `none` is not false. `?` only ever asks "is a value there?", never "is it true?" (decided 2026-12-11), and since 2026-12-15 never "did it succeed?" either: that is `!`. This removes a whole class of bugs where `0` or `""` is taken as missing.

## Equality is opt-in

`==` works on basic types. Any other type opts in by defining `equals(other)`, which `==` calls (decided 2026-12-12). Comparing two objects field by field automatically would be wrong as often as right (two users with the same name are not always the same user), so the class says what equality means.

A shape asks for equality with `Self`, the type of the value itself: `type Equatable = { fun equals(other: Self) -> Bool }` (decided 2026-12-21, [item 249](../spec-questions.md#item-249)). A shape could not name itself in its own members, so before `Self` a generic function could not use `==` at all. Values of different classes are never equal through such a shape, even when one's `equals` would accept the other. Rejected: a bound naming its own parameter (`<T: Equatable<T>>`, as in Rust and Java), which is longer to read and still left a plain shape-typed `a == b` out, and automatic field-by-field `==` and text for every class, which would undo the opt-in above.

## Compile-time copies and run-time tables

V1 compiled every function once for each concrete class passed to a shape-typed parameter (monomorphization), so a field read or method call through a shape is a direct access with no lookup. The price was that a value had to have one known class: a list mixing a `User` and a `Dog` was a compile error.

On 2026-12-12 that limit was lifted with runtime dispatch, and the type of such a value is inferred with no annotation: `if flag { user } else { dog }` has the shape both classes share. Only values that really can be of several classes pay for a lookup in a small table; everything else keeps compiling to direct calls.

## Generics

Generic functions and classes declare their type parameters explicitly: `fun first<T>(items: List<T>) -> T?`, `class Box<T> { value: T }`, with bounds written as shapes, `<T: Named>` (decided 2026-12-12).

Implicit type parameters (any unknown single capital letter becomes one) were chosen first, then revisited the same day: an explicit list makes a typo in a type name an error instead of a new type parameter, and gives bounds a place to go. Single letters such as `T` are allowed as an exception to the no-abbreviations rule, because that is what every reader expects; full names work too. Calls usually leave type arguments out, since the compiler works them out; when the arguments cannot tell (`first<Int>([])`, a function whose only use of `T` is its result), the call writes them (decided 2026-12-16).

## Enums are closed

A class name as a type is open: any value with the same members fits. An enum is closed: only its variants fit, even if another class has the same fields (decided 2026-12-12). That is what lets `match` on an enum be checked for exhaustiveness. See [Objects without inheritance](objects.md#enums-are-sets-of-classes).
