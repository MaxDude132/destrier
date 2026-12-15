# Design rationale: principles

The rest of this documentation says how Destrier works. This section says why. Each page takes one part of the language, states the decision, explains the reasoning, and lists the alternatives that were considered and turned down. The [decision log](../decisions.md) lists every decision in one table, and [every decision in detail](../spec-questions.md) is the full record kept while the compiler was written.

## Where Destrier started

Destrier began from five requirements:

1. **Async is built in.** No `async` keyword and no manual scheduling: a line of code runs as soon as the lines it depends on are done, on a thread pool, never waiting for anything else.
2. **Strong duck typing.** No nominal types: a type says which fields and methods a value needs, and any value that has them is accepted.
3. **Both functional and object-oriented programming.**
4. **Errors are values, like Rust's `Result`**, not exceptions.
5. **Null is not a value but the absence of one, like Rust's `Option`.**

Everything else was designed to make those five work together, and to make the language feel **nicer than Rust**: the same safety around absence and failure, with less ceremony.

## How the five became a language

- Running every line as soon as its inputs exist is only safe if two lines can never touch the same memory. So **nothing can change** after it is made: [Nothing changes](immutability.md).
- Lines that talk to the outside world still need an order, or output would be scrambled. So effects are **ordered per target**, and only per target: [Concurrency without async](concurrency.md) and [Effects and their order](effects.md).
- Duck typing checked at run time would let a missing method crash a program halfway through its parallel work. So shapes are **checked when the program is compiled**, more strictly than TypeScript: [Types are shapes](shapes.md).
- Rust's `Option` and `Result` are safe but wordy. Destrier keeps the safety and **hides the wrappers**: `T?`, `T ! E`, `??`, `?`, `!` and `fail`: [Absence and failure](absence-and-failure.md).
- Object-oriented code without mutation and without nominal types has no use for inheritance. Classes are **composed**, and enums are closed sets of classes: [Objects without inheritance](objects.md).
- With no mutation, reference cycles cannot exist, so **reference counting** is enough and never leaks: [Memory](memory.md).

## Rules of thumb behind many smaller decisions

- **The output of a program never depends on timing.** Anything written to one target comes out in source order, whatever the number of threads. Speed is the only thing that changes. When a choice could make output depend on scheduling, it was rejected or made explicit.
- **Mistakes are compile errors.** A missing field, an unhandled failure, a `match` that misses a case and a name bound twice are all rejected before the program runs, with a message that says how to fix it.
- **Panics mean bugs.** Anything a correct program may meet (a missing file, an index out of range, a division by zero) is a failure value the caller must handle. Only bugs and exhausted resources panic, and a panic cannot be caught.
- **Full words.** Names are not abbreviated, with the exceptions `fun`, `Int`, `Bool` and single-letter type parameters: [Syntax](syntax.md).
- **One way to do it.** One formatter style with no options, one import form, one way to declare a database.
- **Keep the user's code plain.** What the compiler can work out (effects, types of bindings, type arguments, the order of work), the user does not write.

## How decisions were made

The language was specified first (the Destrier V1 spec), then built in five steps: parser, type checker, sequential code generation, effect inference with the dependency graph, and the parallel runtime. Questions that came up while building were put to Maxime, the language's designer, one at a time, with the options and a recommendation. His answers, and the alternatives he rejected, are recorded in [every decision in detail](../spec-questions.md); points the compiler had to settle on its own are marked there as "how the compiler reads it".
