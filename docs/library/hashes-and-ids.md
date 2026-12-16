# Hashes and UUIDs

## Hashes

The `hashing` module gives the hash of a text (of its UTF-8 bytes) in lowercase hexadecimal: SHA-2 (`sha224`, `sha256`, `sha384`, `sha512`), SHA-3 (`sha3_256`, `sha3_512`), and `md5` and `sha1` for the checksums older formats still use (Gravatar addresses, `Content-MD5`, git-style ids). MD5 and SHA-1 are broken for security, since two texts with the same hash can be made: use them only to match what another system computes.

```destrier
from hashing import sha256, md5

print(sha256("hello"))
print(md5("ada@example.org"))
```

```text output
2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824
5bfcf2d8e394674550332640d72db509
```

`hmac_sha256(text, secret)`, `hmac_sha512` and `hmac_sha1` sign a text with a secret, as webhooks do to prove who sent them (GitHub's `X-Hub-Signature-256`, Stripe, Slack). Compare a signature you receive with `security.same_text`, which takes as long whatever the texts hold, never with `==`. [`security.sign`](security.md) gives the same HMAC-SHA256 in base64url.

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

Hashes take text for now; `Bytes` will be accepted too once binary data is part of the language.

## UUIDs

The `uuid` module makes UUIDs (RFC 9562) as text in their usual lowercase form, so they go wherever a `String` goes: JSON fields, database columns, route parameters.

| Function | Gives | Notes |
| --- | --- | --- |
| `uuid4()` | `String` | Random (version 4), 122 random bits |
| `uuid7()` | `String` | Starts with the Unix time in milliseconds (version 7), then 74 random bits: UUIDs made later sort after, which keeps a database index on them compact. It shows when it was made, so prefer `uuid4()` where that must stay private |
| `is_uuid(text)` | `Bool` | 32 hexadecimal digits in groups of 8, 4, 4, 4 and 12 joined by `-`, in either case |
| `uuid_version(text)` | `Int?` | The version digit, `none` when `text` is not a UUID |

```destrier
from uuid import uuid4, uuid7, is_uuid, uuid_version

order = uuid7()
print(order.length())
print(is_uuid(order))
print(uuid_version(order) ?? 0)
print(uuid_version(uuid4()) ?? 0)
print(is_uuid("not-a-uuid"))
```

```text output
36
true
7
4
false
```
