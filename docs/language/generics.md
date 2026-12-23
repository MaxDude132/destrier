# Generics

Functions, classes, enums and shapes can take type parameters. They are declared in angle brackets after the name, and calls usually leave them out: the compiler works them out from the arguments.

```destrier
fun first<T>(items: List<T>) -> T? {
    items.get(0)
}

class Box<T> {
    value: T
}

fun map_box<T, R>(box: Box<T>, transform: (T) -> R) -> Box<R> {
    Box(transform(box.value))
}

fun shout(text: String) -> String { text.uppercase() }
fun double(number: Int) -> Int { number * 2 }

print(first([3, 1, 2]) ?? 0)
print(first(["pear", "fig"]) ?? "none")
print(map_box(Box(21), double).value)
print(map_box(Box("hi"), shout).value)
```

```text output
3
pear
42
HI
```

A type parameter is usually a single capital letter, `T`, `K`, `V`, `R`: the one exception to the rule that names are full words. Full names work too (`<Item>`). A type parameter may not take the name of a type of its own file, such as a class `T` beside `fun first<T>`; the type parameters of other files do not matter, so a program can have classes named `A`, `B` or `T` although the built-in `Pair<A, B>` and library functions such as `parse<T>` use those names.

## Types write their arguments

Where a type is written, its arguments are written too: `Box<Int>`, `Map<String, Int>`, `List<Pair<String, Int>>`. `Box` alone as a type is an error that names the missing parameters. Inside its own class, `Box<T>` means the class itself.

```destrier
class Box<T> {
    value: T
}

fun unbox(box: Box<Int>) -> Int {
    box.value
}

empty: List<Int> = []
print(unbox(Box(7)) + empty.length())
```

```text output
7
```

## Writing type arguments at a call

When the arguments do not say what a type parameter is, write it after the function's name: `first<Int>([])`, `nothing<String>()`. Every parameter is written, in the order the function declares them, and the arguments must then fit.

```destrier
fun first<T>(items: List<T>) -> T? {
    items.get(0)
}

fun nothing<T>() -> List<T> {
    []
}

print(first<Int>([]) ?? 0)
names = nothing<String>()
print((names + ["Ada"]).join(", "))
```

```text output
0
Ada
```

## Methods with type parameters of their own

A method may take type parameters besides its class's. They are worked out from the arguments of each call:

```destrier
class Box<T> {
    value: T

    fun map<R>(change: (T) -> R) -> Box<R> {
        Box(change(self.value))
    }
}

fun double(value: Int) -> Int { value * 2 }
fun tagged(value: Int) -> String { "<{value}>" }

print(Box(21).map(double).map(tagged).value)
```

```text output
<42>
```

## Bounds are shapes

Inside a generic function, an unbounded `T` has no members: it cannot be printed, compared or have its fields read, since it could be anything. A bound, written as a shape, gives it the bound's members, and every type argument must fit it.

```destrier
type Named = {
    name: String
}

class User {
    name: String
    age: Int
}

class City {
    name: String
}

fun names<T: Named>(things: List<T>) -> String {
    fun name_of(thing: T) -> String { thing.name }
    things.map(name_of).join(", ")
}

fun show<T: { fun to_string() -> String }>(value: T) -> String {
    "<{value}>"
}

print(names([User("Ada", 36), User("Max", 30)]))
print(names([City("Montreal")]))
print(show(42))
print(show("text"))
```

```text output
Ada, Max
Montreal
<42>
<text>
```

A type argument that does not fit the bound is an error at the call that gives it:

```destrier error
type Named = {
    name: String
}

fun greet<T: Named>(thing: T) -> String {
    "Hello, {thing.name}"
}

print(greet(42))
```

## Generic shapes

A `type` declaration can take type parameters too, with bounds like a function's. Where the shape is used, its arguments are written and filled in: `Source<Int>` below is the shape `{ fun next() -> Int? }`.

```destrier
type Source<T> = {
    fun next() -> T?
}

class Countdown {
    from: Int

    fun next() -> Int? {
        if self.from > 0 { self.from }
    }
}

fun take<T>(source: Source<T>) -> T? {
    source.next()
}

fun twice(source: Source<Int>) -> Int {
    (source.next() ?? 0) * 2
}

print(take(Countdown(3)) ?? 0)
print(twice(Countdown(4)))
```

```text output
3
8
```

Like any `type`, a generic shape cannot contain itself: recursive data needs a class, as in `class Node<T> { value: T, next: Node<T>? }`.

## Generic enums

An enum's type parameters belong to every variant. A variant whose fields do not use a parameter leaves it open, so it fits any version of the enum:

```destrier
enum Tree<T> {
    Leaf { value: T }
    Branch { left: Tree<T>, right: Tree<T> }
    Empty

    fun total_size() -> Int {
        match self {
            Tree.Leaf { .. } => 1
            Tree.Branch { left, right } => left.total_size() + right.total_size()
            Tree.Empty => 0
        }
    }
}

tree = Tree.Branch(Tree.Leaf(1), Tree.Branch(Tree.Leaf(2), Tree.Empty))
print(tree.total_size())
nothing: Tree<String> = Tree.Empty
print(nothing.total_size())
```

```text output
2
0
```

## How it compiles

Generic code costs nothing at run time: the compiler makes one copy of a generic function for each set of concrete types it is called with, and one copy of a generic class for each set of type arguments (monomorphization). `Box<Int>` and `Box<String>` are different classes once compiled, and both still fit any shape their members fit.

Not available yet: writing the type arguments of a method's own parameters at the call (`box.map<String>(name)`: they are worked out from the arguments), and a bound meaning "can be compared with `==`" that basic types also fit. The reasons behind explicit type parameters are in [the rationale](../rationale/shapes.md#generics).
