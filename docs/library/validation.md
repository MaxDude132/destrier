# Validation

`from validation import Invalid`

A class checks its own values with a `validate` method that gives the value back, or fails with an `Invalid` naming what is wrong. The `validation` module holds `Invalid`, and it works everywhere: in a server, in a page in the browser, in a desktop or phone app. A class written once, in a file both sides import, is checked the same way before a page sends it and when the server receives it.

```destrier
from validation import Invalid

class Signup {
    name: String
    age: Int

    fun validate() -> Signup ! Invalid {
        if self.name.trim() == "" {
            fail Invalid("a name is needed", field = "name")
        }
        if self.age < 13 {
            fail Invalid("you must be 13 or older", field = "age")
        }
        self
    }
}

fun shown(signup: Signup) -> String {
    match signup.validate() {
        Failure(problem) => "{problem.field}: {problem.message}"
        good => "welcome, {good.name}"
    }
}

print(shown(Signup("Ada", 36)))
print(shown(Signup("Bob", 9)))
```

```text output
welcome, Ada
age: you must be 13 or older
```

`Invalid` has a `message`, the `field` at fault (empty when none) and a `location` (empty, or where a server reads the field from: `"path"`, `"query"`, `"header"`, `"cookie"`, `"body"`). Its `status()` is 422.

- **In a server**, a body class's `validate` runs once the body is decoded, before the handler, and its failure is answered as a 422 list; a handler or dependency may fail with `Invalid` too (see [Web servers](server.md#what-a-handler-reads)). `server` passes `Invalid` on, so `from server import Invalid` is the same class.
- **In a page or an app**, call `validate()` on what was typed, for instance in `update` before a `fetch`, and show the message next to its field.
