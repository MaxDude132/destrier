# Hashes and UUIDs

## Hashes

The `hashing` module gives the hash of a text (of its UTF-8 bytes) or of `Bytes` in lowercase hexadecimal: SHA-2 (`sha224`, `sha256`, `sha384`, `sha512`), SHA-3 (`sha3_256`, `sha3_512`), and `md5` and `sha1` for the checksums older formats still use (Gravatar addresses, `Content-MD5`, git-style ids). MD5 and SHA-1 are broken for security, since two texts with the same hash can be made: use them only to match what another system computes.

```destrier
from hashing import sha256, md5

print(sha256("hello"))
print(md5("ada@example.org"))
```

```text output
2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824
5bfcf2d8e394674550332640d72db509
```

`hmac_sha256(data, secret)`, `hmac_sha512` and `hmac_sha1` sign a text or bytes with a secret (a text or bytes too), as webhooks do to prove who sent them (GitHub's `X-Hub-Signature-256`, Stripe, Slack). Compare a signature you receive with `security.same_text`, which takes as long whatever the texts hold, never with `==`. [`security.sign`](security.md) gives the same HMAC-SHA256 in base64url.

```destrier
from hashing import hmac_sha256
from security import same_text

body = "\{\"action\":\"opened\"}"
secret = "a webhook secret"
received = "sha256=" + hmac_sha256(body, secret)
print(same_text(received, "sha256={hmac_sha256(body, secret)}"))
```

```text output
true
```

A hash from this module is not the way to store a password: [`security.hash_password`](security.md) is salted and slow on purpose.

Hashes take text or `Bytes` (anything with a `to_bytes` method), so a file read with `files.read_bytes` or a body can be hashed as it is: `sha256(response.body)`. For a CRC-32, see [`crc32`](zip.md).

## UUIDs

The `uuid` module's `Uuid` is an id made without asking anyone, unique everywhere (RFC 9562). A `Uuid` goes where ids go: it is written as text in JSON, is a `UUID` column in Postgres (text in SQLite, see [databases](sql.md)), and a server reads it from a route's path or query, answering 422 to a text that is not one (see [web servers](server.md)).

| Method | Gives | Notes |
| --- | --- | --- |
| `Uuid.random()` | `Uuid` | Random (version 4): 122 random bits |
| `Uuid.time_ordered()` | `Uuid` | The Unix time in milliseconds, then 74 random bits (version 7): UUIDs made later sort after, which keeps a database index on them compact. It shows when it was made, so prefer `Uuid.random()` where that must stay private |
| `Uuid.parse(text)` | `Uuid ! UuidError` | 32 hexadecimal digits in groups of 8, 4, 4, 4 and 12 joined by `-`, in either case, of any version |
| `Uuid.nil()` | `Uuid` | Every bit 0 |
| `text` | `String` | The field: lowercase, as `to_string` gives it |
| `version()` | `Int` | 4 for `random`, 7 for `time_ordered` |
| `made_at()` | `Instant?` | When a time-ordered UUID was made, to the millisecond; `none` for other versions |
| `==` | `Bool` | The same UUID, whatever the case it was written in |
| `compare(other)` | `Int` | Orders UUIDs as their text, so time-ordered ones by time: a `Uuid` can be a map key, a set item, and be sorted |

```destrier
from uuid import Uuid, UuidError

order = Uuid.time_ordered()
print(order.text.length())
print(order.version())
print(Uuid.random().version())
print(order == Uuid.parse(order.text.uppercase())!)
print(Uuid.parse("0192F1C4-7E3A-7B1E-9C4D-5A6B7C8D9E0F")!)
match Uuid.parse("order 12") {
    Failure(error) => print(error)
    found => print(found)
}
```

```text output
36
7
4
true
0192f1c4-7e3a-7b1e-9c4d-5a6b7c8d9e0f
not a UUID: "order 12"
```

`Uuid` works in browser pages too: `Uuid.random()` and `Uuid.time_ordered()` take the browser's randomness, a page reads a `Uuid` field from JSON as the server writes it, and a page route can take one from its path (`@app.route("/orders/{id}")` with `id: Uuid`, see [routes](browser.md#pages-and-links-routes)).
