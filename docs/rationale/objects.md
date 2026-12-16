# Objects without inheritance

**Decision:** classes are declared Python-style, with fields and methods in the class body. There is no inheritance: reuse comes from composition, and shapes play the part of interfaces. Enums are closed sets of variants, and each variant is a class. (Decided 2026-12-11 and 12.)

## Why both functional and object-oriented

Supporting both styles was a starting requirement. Functions are values and can be passed, returned and stored, lists have `map`, `filter` and `fold`, and `match` is as strong as Rust's. Classes give data a name, methods and a place for related code. Because nothing can change, a method is just a function with a `self`, and objects are values like any other.

## Why no inheritance

Inheritance mixes two things: reusing code, and saying a value can be used in place of another. In Destrier the second is already done by [shapes](shapes.md): any value with the right members fits. That leaves code reuse, which composition does without the fragile base class problem, deep hierarchies or the question of which `super` method runs.

To make composition as convenient as inheritance, a field can be **exposed** (decided 2026-12-12): `expose owner: User` makes `owner`'s fields and methods members of the class, so `account.greeting()` runs `account.owner.greeting()`, and `Account` fits every shape `User` fits. The details were decided one by one:

- Exposure chains: when `User` exposes `address`, a class exposing a `User` gets `city` too.
- `equals`, `to_string` and `to_bool` pass through like any method.
- `with` copies and patterns reach exposed fields.
- The class's own members win over exposed ones; two exposed fields offering the same member is an error at the class.

## `self` is implicit

`self` is never written as a parameter: `fun greeting() -> String { "Hi {self.name}" }` (decided 2026-12-12). Inside a method, fields are always reached through `self.`, so a bare name is always a local binding or parameter, never a field.

Whether a function in a class is a method or a function of the class is inferred: if its body uses `self`, it is a method; if not, it can be called on the class, `User.guest()`. A `static` keyword and a separate block for class functions were rejected as noise for something the compiler can see.

## Enums are sets of classes

`enum Shape { Circle { radius: Float }, Square { side: Float }, Empty }` (decided 2026-12-12). Each variant is a real class, built and matched like one. Classes are already how Destrier names data, so making each variant a class means a variant has named fields, can have methods, and works anywhere a class does, with nothing new to learn.

- Variant names are scoped to their enum: `Shape.Circle(radius = 1.0)`, so two enums can both have an `Empty`.
- A `fun` in the enum body belongs to the enum and usually matches on `self`; variants may define their own methods.
- Enums are closed, so `match` on a `Shape` must cover every variant, and leaving one out is an error that names it.

## Special methods instead of operator overloading

Four methods have a meaning to the language: `to_string()` is what `print` and `"{...}"` use, `equals(other)` is what `==` calls, `to_bool()` lets a value be an `if` condition, and `compare(other)`, beside `equals`, orders a class as map keys, set items and in `sorted()` (decided 2026-12-16, item 139). There is no other operator overloading: `+` on a class would hide a call behind a symbol.

## Annotations wrap functions

Annotations (decided 2026-12-14, for the web server) are user-definable wrappers, as in Python: `@logged` above `fun add` means `add` is what `logged(add)` gives. Compile-time markers known only to the library, and user-declared metadata, were rejected: a wrapper is just a function, so it can be written, read and tested like one. Wrappers are typed with argument packs (`(...Arguments) -> R`), so the wrapped function keeps its exact signature, which the server reads to decode requests.
