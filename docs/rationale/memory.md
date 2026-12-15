# Memory

**Decision:** memory is managed automatically by compiler-optimized reference counting, and nothing about memory appears in source code (approved 2026-12-11).

## Why reference counting

Because nothing can be mutated, a value can only point to values that existed before it. Reference cycles are therefore impossible, and reference counting frees everything: its one weakness does not apply.

| Approach | Fit for Destrier |
| --- | --- |
| **Reference counting (chosen)** | Strong. No cycles to worry about, memory is freed as soon as the last user finishes, no pauses, and simple to generate in LLVM. The cost is counting traffic, especially atomic counts across threads, which the optimizations below reduce. |
| Tracing garbage collector | Weak. Its main advantage, collecting cycles, is not needed. It adds pauses, needs stack maps from LLVM, and a parallel collector is a large project on its own. |
| Arenas or regions | Partial. Great for temporaries inside one task, but values that flow to other tasks would have to be copied out. Useful later as an optimization, not as the model. |
| Ownership and borrowing (Rust) | Poor. It requires lifetime rules visible to the programmer, the opposite of "nicer than Rust". |

## How it works

- `Int` (when small), `Float`, `Bool` and `Unit` are plain machine values, never counted. Strings, lists, objects and function values live on the heap with a count in their header. Optional values and failures are small structs, never heap allocations.
- **Drop after last use.** The dependency graph tells the compiler exactly which statements read a value, so it is released right after the last one, not at the end of a scope.
- **Iterative freeing.** Freeing a list of a million items cannot overflow the stack.
- **Borrowed parameters.** A function that only reads a parameter borrows it: the caller passes its binding without counting it, since the binding keeps the value alive for the whole call. A recursive helper passing the same text and list down at every step no longer counts them at every step. Items read from a borrowed list (`tokens.get(i) ?? ""`) are borrowed too.
- **Reuse when unique.** `items.append(item)` grows the list in place when nothing else holds it, and `map.with(key, value)`, `map.without(key)` and the same on sets change the tree in place, so code stays immutable while running at mutable speed.
- **Stack objects.** An object or function value that nothing can hold once the function making it returns (read by helpers, handed to an eager `map` or `fold`, then dropped) lives in that function's stack frame instead of the heap. When only that function counts it, the counting folds away too, and often the whole object, its fields becoming plain values. It is still dropped at the same moment.

## Staging

The spec planned this in stages, and the compiler follows it:

- **V1 (done):** atomic reference counting on every heap value, drop after last use, iterative freeing, in-place reuse for `List.append` and for `with`/`without` on maps and sets, stack allocation of objects and function values that never leave a function.
- **Started:** removing counting operations at compile time (as in Koka's Perceus and Lean 4): borrowed parameters and borrowed list reads are done.
- **Next:** more of it (function values called by `map`, `fold` and the others still take their arguments counted), and non-atomic counts for values never shared between tasks. Atomic counts were measured to cost little so far (see the repository's `benchmarks/`).
- **Later:** more in-place reuse (`with` on classes, `List.map`, strings).

If a future feature lets a value point to a newer one (lazy values, recursive closures), cycles become possible, and the feature would need a cycle collector or a rule preventing them. That is a design constraint on those features.
