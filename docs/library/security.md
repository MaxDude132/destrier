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

## Random tokens

`random_token(bytes = 32)` gives that many random bytes from the system, in base64url: for API keys, password reset links and session ids.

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

This is what the server's [sessions](server.md#signing-in) use.

## JSON Web Tokens

For tokens that other services read, `encode_jwt(claims, secret)` makes a JSON Web Token signed with HS256, from the claims' JSON, and `decode_jwt(token, secret)` checks one and gives its claims' JSON. `expires_in` adds the `exp` claim. `decode_jwt` fails when the token is not signed with HS256 (it accepts no other algorithm, and never `none`), when its signature is wrong, when `exp` has passed or when `nbf` has not come yet.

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

## Hashes

`sha256(data)` gives the SHA-256 digest of text or bytes, as 32 [`Bytes`](text-lists-numbers.md#bytes): `.to_hex()` writes the usual 64 digits. Use it for checksums and for naming files by their content, not for passwords, which go through `hash_password`, slow on purpose.

```destrier
from security import sha256

print(sha256("abc").to_hex())
print(sha256("abc".to_bytes()) == sha256("abc"))
print(sha256("").length())
```

```text output
ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad
true
32
```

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
