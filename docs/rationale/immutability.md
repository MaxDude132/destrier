# Nothing changes

**Decision:** no value can change after it is made: not a binding, not a field, not a list. `name = value` always makes a new binding, there is no `let`, `var` or `const`, and a name cannot be bound again while it is in scope. (Decided 2026-12-11.)

## Why

Immutability is what makes [implicit concurrency](concurrency.md) possible. When nothing changes:

- the dependency graph is exact: a statement depends on the statements that made what it reads, and on nothing else;
- two statements running at the same time can never race, so the language needs no locks, atomics or ownership rules;
- a value can be shared between threads freely, and passing it costs nothing;
- reference cycles cannot be built, since a value can only point to values older than itself, which makes [reference counting](memory.md) complete.

It also makes programs easier to read: a name means the same thing on every line where it is visible.

## Why no keyword

Since every binding is immutable, a keyword would only say what is always true. `name = value` reads like the math it is. Without a keyword, rebinding a name had to be forbidden, or `count = count + 1` would look like mutation while silently making a new name.

## Why no rebinding, even in a nested scope

`count = count + 1` is an error that says to choose a new name. Allowing shadowing in inner blocks was considered; the decision was to forbid rebinding everywhere in a function for now, and revisit only if it becomes a problem in practice. A name that cannot change meaning keeps code easy to follow, and the error is cheap to fix.

## Living without mutation

- **Copies with changes.** `user.with(age = 31)` copies an object with some fields replaced. `list.append(item)` returns a new list.
- **No `while` loop.** Without mutation its condition could never change. Loops are `for` over a list or range, list methods (`map`, `filter`, `fold`), or recursion, and tail calls never grow the stack.
- **State lives outside.** Anything that must persist between calls goes in a file or a database. Even [websockets](web.md#websockets-without-mutation) pass their state along as values instead of changing it.

## The cost, and how it is paid back

Copying on every change would be slow. The compiler avoids it where nobody can tell: when the only reference to a list is being replaced, `items.append(item)` grows it in place instead of copying, so building a list one item at a time takes linear time. Maps and sets are persistent trees, so `with` copies only one path of the tree, and when nothing else holds the map it changes that path in place instead. More in-place reuse is planned ([Memory](memory.md)).
