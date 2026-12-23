# Concurrency without async

**Decision:** there is no `async`, `await`, future, thread or lock in the language. The compiler builds a dependency graph of every block, and a thread pool runs each statement as soon as the bindings it reads exist.

## The problem with async/await

In most languages, concurrency is something the programmer writes:

- **It spreads.** A function that awaits must itself be `async`, so its callers must be too. Code splits into two colors that do not mix well, and a library has to pick one.
- **It is easy to get wrong.** Forgetting an `await`, awaiting in a loop when the calls could have run together, or holding a lock across an `await` are common bugs. Running two independent calls at the same time takes extra code (`join`, `gather`, `Promise.all`), so code is sequential by default even when it does not need to be.
- **It only covers waiting.** `async` helps with input and output; spreading computation over cores needs a second tool (threads, a thread pool, parallel iterators).

The starting requirement was the opposite: *as soon as a line's dependencies are done, that line can run.* The programmer writes code in the order that reads best, and the compiler finds what can overlap.

## Why it is safe

Running lines out of order is normally dangerous because two of them may touch the same memory. In Destrier nothing can be changed after it is made ([Nothing changes](immutability.md)), so the only thing a statement can depend on is a value another statement made. Those dependencies are exactly the names it reads, which the compiler sees. The graph is therefore exact, and it has no cycles, since a name can only be read after it is bound:

- no data races, because nothing is written twice;
- no deadlocks, because nothing waits in a cycle;
- no lost updates, because nothing is updated.

The one thing that still needs an order is the outside world, which is handled by ordering effects per target: see [Effects and their order](effects.md).

## "Can run as soon as ready" is a permission

The spec makes running early a permission, not an obligation. Spawning a task for every addition would cost far more than the addition, so the compiler and runtime choose:

- A block runs on the pool only when one of its statements does real work (a call, a loop, a file operation) and does not depend on every other statement.
- Blocks whose runs take less than about 20 microseconds stop using the pool after a few runs, and a block runs in order when the pool is already busy.
- The value of a function's last statement runs in the function itself, so a tail call stays a tail call and recursion of any depth works as a loop. So does a function that only adds to what a call of its own gives (`1 + count(rest)`).

None of this changes what a program prints, only how fast it runs.

## Decisions along the way

**Effects after a line that may fail do not wait for it** (decided 2026-12-12). With `write_file("a.txt", a)!` followed by `print("done")`, the print may happen before the write fails. The alternative, making every effect wait for each earlier statement that may leave the function, would make output identical in every case, but it would run every file operation written with `!` one at a time, which is most of them. The spec's guarantee was kept instead: when nothing fails, the output is exactly that of running in order; when something fails, effects on other targets written after the failing line may or may not have happened. [Atomic blocks](effects.md#all-or-nothing-atomic) cover the cases where that matters.

**Effects wait for a `return` or `fail` written before them** (2026-12-16, issue #143). A guard clause, `if Item.filter(...).exists()! { return () }` then `print("adding")`, is control flow and not a failure, so the rule above did not cover it: the `print` acts on the console and the `if` reads a table, so the print ran even when the function had returned, and output differed from a run in order although nothing failed. A statement with effects now waits for every earlier statement of its block holding a `return` or `fail` written out. That costs little, since guards are few and cheap, unlike the `!` on every file operation. `fail` is treated like `return` because `if taken { fail Taken }` is the same guard with a failure as its value. `panic` stays outside: it ends the program.

**Effects written before an early exit always run** (decided 2026-12-12). When a function leaves early, only the effects written after the exit are cancelled. A `print` above a failing line always appears, so a program's output never depends on how fast the failing line was.

**Nothing runs ahead of an early exit when it could recurse** (decided 2026-12-12: always wait, the safe rule). Recursion is how Destrier loops, and its base case is often an early exit: `if n == 0 { return 0 }` then `rest = count(n - 1)`. Starting `count(n - 1)` before the `if` decides would recurse forever. So a statement that may call a recursive function waits for every earlier statement of its block that may leave.

**Clock reads wait for the work above them** (decided 2026-12-12, revised 2026-12-14). At first `now()` followed the target rule strictly: it was ordered only with other clock reads, so `finish = now()` could run before the work written above it, and timing a request could read 0 ms. The sample programs ran into exactly that. The rule was changed so that `now()` waits for every statement above it in its block; statements below still do not wait for it unless they use its value. A `measure` helper was considered and rejected: timing code should just work as written.

**`sleep` is a barrier** (decided 2026-12-13). `sleep(duration)` waits for everything above it in its block, and everything below waits for it. Ordering it only with clock reads, or leaving it out, were rejected: someone who writes a pause means "pause here".

**Items with effects run together when their targets differ** (decided 2026-12-14). Pure `map`, `filter` and `for` expressions already ran items in parallel. The URL checker sample showed that `urls.map(check)` still sent requests one by one. Now `map` over a list and a `for` statement over a list run items at the same time when their files or URLs differ, and keep the order of items that share one. Restricting this to `map` alone, or keeping every effectful item in order, were rejected.

**Runtime dispatch of mixed classes** (decided 2026-12-12). V1 compiled one copy of each function per concrete class, which meant a list could not hold two classes. Runtime dispatch was added so values of several classes work, while values of one class keep compiling to direct calls: see [Types are shapes](shapes.md#compile-time-copies-and-run-time-tables).

## What was rejected

- **Explicit `async`/`await`, futures or threads**: the requirement was that the programmer writes none of it.
- **Green threads with mutable shared state** (Go style): needs locks or channels, and races become possible again.
- **Purely functional effects (monads, effect handlers in types)**: they make effects visible in every signature, which the language wanted to infer instead ([Effects and their order](effects.md)).
