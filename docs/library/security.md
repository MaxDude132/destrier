# Security

`from security import hash_password, verify_password, random_token, seal, unseal, encode_jwt, decode_jwt, sign, same_text, TokenError`

The `security` module holds what an app needs to keep passwords and tokens safe. All of it is native, built into `dst`: Argon2id for passwords, AES-256-GCM for sealed tokens, HMAC-SHA256 for signatures, and randomness from the system.

## Passwords

`hash_password(password)` gives what to store in place of a password: an Argon2id hash with a random salt, written as a PHC string. `verify_password(password, hash)` checks a password against it.

```destrier
from security import hash_password, verify_password

stored = hash_password("correct horse")
print(stored.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"))
print(verify_password("correct horse", stored))
print(verify_password("wrong horse", stored))
print(hash_password("correct horse") == stored)
```

```text output
true
true
false
false
```

Two hashes of one password differ, because each has its own salt. Hashing takes about 20 MB of memory and a few tens of milliseconds, on purpose: it makes guessing passwords from a stolen database slow. These are OWASP's settings (19 MiB, 2 passes, 1 lane). A hash made with other Argon2id settings, by Destrier or by another language's library, is checked with its own settings, so stored hashes stay valid if the settings change.

`verify_password` also takes no hash at all, for a name nobody has: it is then `false`, after as long as a wrong password takes. A sign-in that answers faster for a name that does not exist tells anyone which names do, so look the person up, then always check:

```destrier
from security import verify_password

class Person {
    name: String
    password: String
}

fun found(name: String) -> Person? {
    none
}

person = found("nobody")
print(verify_password("a guess", person? { person.password }))
```

```text output
false
```

## Random tokens

`random_token(bytes = 32)` gives that many random bytes from the system, in base64url: for API keys and session ids. (For links sent by mail, the [authentication](authentication.md) module has tokens that work once.)

```destrier
from security import random_token

print(random_token().length())
print(random_token(bytes = 16).length())
print(random_token() == random_token())
```

```text output
43
22
false
```

## Sealed tokens

`seal(text, secret)` encrypts and signs a text into a token: only who knows `secret` can read the token or make one, and any change to it is noticed. `unseal(token, secret)` gives the text back, or fails with `TokenError`. With `expires_in`, `unseal` refuses the token after that long. The secret needs at least 32 characters. Read it from the environment, not from the code.

To seal a value, seal its JSON:

```destrier
from security import seal, unseal, TokenError
from json import to_json, parse
from time import Duration

class Claims {
    user: Int
    role: String
}

secret = "a secret of thirty-two characters!"
token = seal(to_json(Claims(7, "admin")), secret, expires_in = Duration.of_hours(1))
match unseal(token, secret) {
    Failure(error) => print(error.message)
    text => print(text)
}
match unseal(token, "another secret, also thirty-two characters") {
    Failure(error) => print(error.message)
    text => print(text)
}
```

```text output
{"user":7,"role":"admin"}
the token was not sealed with this secret, or was changed
```

When one secret seals several kinds of tokens, say what each is for: `seal(text, secret, purpose = "invitation")` makes a token that only `unseal(token, secret, purpose = "invitation")` opens, so a token of one kind never passes for another.

```destrier
from security import seal, unseal, TokenError

secret = "a secret of thirty-two characters!"
invitation = seal("ada@example.com", secret, purpose = "invitation")
print(unseal(invitation, secret, purpose = "invitation")!)
match unseal(invitation, secret) {
    Failure(error) => print(error.message)
    text => print(text)
}
```

```text output
ada@example.com
the token was not sealed with this secret, or was changed
```

This is what the server's [sessions](server.md#signing-in), [`OneUse`](authentication.md) and [`oauth`](oauth.md) use, each with a purpose of its own, so an app needs one secret for all of them.

## JSON Web Tokens

For tokens that other services read, `encode_jwt(claims, secret)` makes a JSON Web Token signed with HS256, from the claims' JSON, and `decode_jwt(token, secret)` checks one and gives its claims' JSON. `expires_in` adds the `exp` claim. `decode_jwt` fails when the token is not signed with HS256 (it accepts no other algorithm, and never `none`), when its signature is wrong, when `exp` has passed, when `nbf` has not come yet, or when either is not a number.

```destrier
from security import encode_jwt, decode_jwt, TokenError
from json import to_json, parse, JsonError
from time import Duration

class Claims {
    sub: String
    admin: Bool
}

fun main() -> () ! TokenError {
    secret = "a secret of thirty-two characters!"
    token = encode_jwt(to_json(Claims("ada", true)), secret, expires_in = Duration.of_minutes(15))
    print(token.split(".").length())
    claims = decode_jwt(token, secret)!
    match parse<Claims>(claims) {
        Failure(error) => print(error.message)
        found => print("{found.sub} {found.admin}")
    }
}

main()!
```

```text output
3
ada true
```

A JSON Web Token is signed, not encrypted: anyone who holds one can read its claims. Within one app, `seal` keeps them private too.

## Signatures

`sign(text, secret)` gives the HMAC-SHA256 signature of a text, in base64url: to check that a text (a webhook's body, a link) comes from who knows the secret. `same_text(first, second)` compares two texts in a time that does not depend on where they differ, which is how signatures and tokens should be compared.

```destrier
from security import sign, same_text

secret = "a secret of thirty-two characters!"
signature = sign("order 42 paid", secret)
print(same_text(signature, sign("order 42 paid", secret)))
print(same_text(signature, sign("order 43 paid", secret)))
```

```text output
true
false
```
