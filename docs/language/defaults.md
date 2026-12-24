# Default values

Parameters and class fields can have default values, written after the type. A call or a constructor may then leave them out.

```destrier
fun connect(host: String, port: Int = 80, secure: Bool = port == 443) -> String {
    "{host}:{port} secure={secure}"
}

class Request {
    url: String
    method: String = "GET"
    retries: Int = if method == "GET" { 3 } else { 0 }
}

print(connect("example.com"))                 // port 80, secure false
print(connect("example.com", 443))            // secure follows the port
print(connect("example.com", secure = true))  // skip `port` by naming `secure`
request = Request("example.com/upload", method = "POST")
print("{request.method} {request.retries}")
print(Request("example.com").retries)
```

```text output
example.com:80 secure=false
example.com:443 secure=true
example.com:80 secure=true
POST 0
3
```

The rules:

- A default is any expression. It can use the parameters or fields before it, and a method's default can use `self`.
- It is worked out at each call that leaves the argument out, after the arguments the call gives. A default with an effect has it at each such call, and its effects are ordered like any other (a default that names a file orders calls by that file).
- Parameters and fields with defaults come after all the others. Positional arguments come first, then named ones, so naming a later parameter skips the ones in between.
- `!` in a default passes a failure up from the function being called, as it would in its body.
- `with` copies keep the copied values: a field left out of `with` keeps its value, not its default.

A required parameter after a defaulted one is an error:

```destrier error
fun greet(greeting: String = "Hello", name: String) -> String {
    "{greeting}, {name}"
}

print(greet(name = "Ada"))
```

Defaults belong to the declaration, not to its type. A function used as a value (`increment = add`) and anything called through a function type takes every argument. Shapes cannot declare defaults. Reading a class from JSON (`parse<T>`) still needs every field in the text.

A class used as a type takes any value with the same members (see [generics and shapes](generics.md)), and that value's class need not declare the same defaults, or any. A call that leaves arguments out takes them from the class the binding is declared with, then runs the value's own method:

```destrier
class Bell {
    name: String

    fun ring(times: Int = 2) -> String {
        "the {self.name} rings {times} times"
    }
}

class Horn {
    name: String

    fun ring(times: Int) -> String {
        "the {self.name} honks {times} times"
    }
}

fun announce(bell: Bell) -> String {
    bell.ring()
}

print(announce(Bell("door")))
print(announce(Horn("car")))
```

```text output
the door rings 2 times
the car honks 2 times
```

A function declared inside another one follows the same rules, and its defaults can use the names around it:

```destrier
fun report(unit: String) -> String {
    fun show(value: Int, suffix: String = unit) -> String {
        "{value} {suffix}"
    }
    "{show(3)}, {show(4, "m")}"
}

print(report("km"))
```

```text output
3 km, 4 m
```

Such a function passes every argument when it calls itself: its defaults are worked out by a helper declared after it, which its own body cannot reach.

Defaults are also how the web server's dependencies are declared (`user: User = depends(current_user)`): see [web servers](../library/server.md#dependencies).
