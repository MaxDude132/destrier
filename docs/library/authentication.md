# Accounts

`from authentication import OneUse, Granted, LinkError, email_address, password_problem, PasswordProblem, Authenticator, authenticator, new_authenticator, recovery_codes, code_hash, use_recovery_code`

The server's [sessions](server.md#signing-in) remember who is signed in, and the [`security`](security.md) module hashes passwords. The `authentication` module holds the rest of what accounts need and is easy to get wrong: links sent by mail that work once, checks of a new password, and a second step when signing in. It works with the app's own table of users, its mails and its pages, and keeps nothing itself.

## Links that work once

`OneUse(purpose, secret, current)` makes and checks the tokens of links sent by mail, to choose a new password or to confirm an address:

| | Gives | |
| --- | --- | --- |
| `links.token(account, value = "")` | `String` | A token for an account (its id), about a `value` such as a new address |
| `links.check(token)` | `Granted ! LinkError` | Its `account` and `value`, when it still works |

`current` is a function that gives, for an account, something that changes when the link is used, or `none` when there is no such account any more. That is what makes a token work once, without a table of tokens: it is tied to what `current` gave when it was made. To reset a password, give the password's hash. Once the password changes, by this link or in any other way, every link made before stops working. To confirm or change an address, give the address and whether it is confirmed.

Tokens expire after an hour, or after `expires_in`. They are encrypted and signed with `secret` ([sealed](security.md#sealed-tokens)), which needs at least 32 characters, and a token of one `purpose` is refused by the others, so that one secret serves for all. A `LinkError` is `Wrong` (cut short, changed, or made for something else), `Expired` or `Used`. Its `status()` is 400.

## A new password by mail

```destrier
from authentication import OneUse, email_address, password_problem, LinkError
from http import Request
from security import hash_password, verify_password
from server import Server, Form, Limit, SignIn, SignedIn, memory_store, sessions
from sql import sqlite, SqlError
from time import Duration

database Site on sqlite(":memory:") {
    table Person {
        email: String unique
        password: String
    }
}

class Refused {
    message: String

    fun status() -> Int {
        400
    }
}

fun refused(error: LinkError) -> Refused {
    Refused(error.to_string())
}

fun broken(error: SqlError) -> Refused {
    Refused("try again later")
}

// The links are tied to the password's hash: a new password ends them.
fun password_of(id: Int) -> String? {
    match Person.get(Person.id == id) {
        Failure(_) => none
        person => person.password
    }
}

fun resets() -> OneUse {
    // A real app reads its secret from the environment.
    OneUse("password reset", "a secret of thirty-two characters!", password_of)
}

app = Server(
    middleware = [sessions("another secret, thirty-two long!!", store = memory_store())],
)

@app.job
fun send_reset(address: String) -> () ! SqlError {
    person = Person.filter(Person.email == address).first()! ?? return
    // A real app sends a mail with the `mail` module.
    print("to {person.email}: /reset?token={resets().token(person.id).slice(0, 0)}...")
}

// The answer is the same, and takes as long, whether or not the address has an
// account: a job finds out.
@app.post("/forgot", limit = Limit(20, per = Duration.of_hours(1)))
fun forgot(email: String, request: Request) -> String ! Refused {
    said = "If this address has an account, a mail is on its way."
    address = email_address(email) ?? return said
    // Three mails an hour for one address, whoever asks.
    fun same(_: Request) -> String {
        address
    }
    by_address = Limit(3, per = Duration.of_hours(1), name = "reset", key = same)
    match by_address.take(request) {
        Failure(_) => ()
        _ => send_reset.later(address)
    }
    said
}

class NewPassword {
    token: String
    password: String
}

@app.post("/reset")
fun reset(form: Form<NewPassword>) -> SignIn<Int> ! Refused {
    id = resets().check(form.token).map_failure(refused)!.account
    person = Person.get(Person.id == id).map_failure(broken)!
    problem = password_problem(form.password, about = [person.email])
    problem? { fail Refused(problem.to_string()) } else { () }
    person.with(password = hash_password(form.password)).save().map_failure(broken)!
    SignIn(id, end_others = true)
}

@app.get("/me")
fun me(id: SignedIn<Int>) -> String {
    "person {id}"
}

ana = Person.create("ana@example.com", hash_password("an old password"))!
print(app.test(Request.post("/forgot?email=Ana@Example.com", "")).text()!)
print(app.test(Request.post("/forgot?email=nobody@example.com", "")).text()!)
print("{app.run_jobs()} jobs")

fun choose(token: String, password: String) -> String ! TextError {
    form = "token={token}&password={password}"
    request = Request.post("/reset", form)
        .with_header("content-type", "application/x-www-form-urlencoded")
    answer = app.test(request)
    "{answer.status} {answer.text()!}".trim()
}

token = resets().token(ana.id)
print(choose(token, "Password1")!)
print(choose(token, "a+quiet+green+river")!)
print(choose(token, "another+green+river")!)
print(verify_password("a quiet green river", password_of(ana.id)))
```

```text output
If this address has an account, a mail is on its way.
If this address has an account, a mail is on its way.
to ana@example.com: /reset?token=...
2 jobs
400 {"message":"this password is too common"}
204
400 {"message":"this link was already used"}
true
```

`SignIn(id, end_others = true)` signs the person in and ends their sessions everywhere else, and `SignOut(everywhere = true)` ends them all. For that the sessions must be kept on the server, in a [`store`](server.md#signing-in) that has `forget_all`: a sealed cookie cannot be taken back.

## Confirming and changing an address

The same links confirm an address. The token's `value` is the address, so it confirms that one and no other. Let `current` give the address in use and whether it is confirmed, so that the link stops working once used:

```destrier check
from authentication import OneUse
from sql import sqlite

database Site on sqlite("site.db") {
    table Person {
        email: String unique
        confirmed: Bool = false
    }
}

fun address_of(id: Int) -> String? {
    match Person.get(Person.id == id) {
        Failure(_) => none
        person => "{person.email} {person.confirmed}"
    }
}

fun addresses() -> OneUse {
    OneUse("address", "a secret of thirty-two characters!", address_of)
}

// Confirms the address of the link, at sign-up or as a new one. Gives the
// address it replaces, which should be told of the change.
fun confirm(token: String) -> String ! String {
    fun why(error: { fun to_string() -> String }) -> String {
        error.to_string()
    }
    granted = addresses().check(token).map_failure(why)!
    person = Person.get(Person.id == granted.account).map_failure(why)!
    // `unique` refuses an address that someone else confirmed in the meantime.
    match person.with(email = granted.value, confirmed = true).save() {
        Failure(_) => fail "this link is not valid"
        _ => person.email
    }
}
```

- The old address stays in use until the link sent to the new one is opened. Tell the old one of the change.
- When someone asks for an address that another account has, answer as for any other, and send that address a mail that says so instead of a link.
- `email_address(text)` gives an address as it should be kept: trimmed and in lowercase, so that `Ann@Example.com` and `ann@example.com` are one in a `unique` column. It gives `none` for a text that cannot be an address.

## Checking a new password

`password_problem(password, about = [], least = 8, most = 256)` gives what is wrong with a password, or `none`. A `PasswordProblem` is `TooShort` (with `least`), `TooLong` (with `most`), `Common` (one of about a thousand that are tried first, digits added at the end or not) or `Personal` (little more than one of the texts of `about`: the person's name, their address). Its `to_string()` says it in English; `match` on it to say it otherwise. There are no rules on digits and symbols, which make passwords harder to remember rather than to guess.

## Codes of an authenticator app

An authenticator app shows a code of six digits that changes every 30 seconds (TOTP, RFC 6238), made from a key it shares with the server.

| | Gives | |
| --- | --- | --- |
| `new_authenticator()` | `Authenticator` | A new key |
| `authenticator(text)` | `Authenticator?` | The one whose key is `text`, in Base32, as stored by this or another program |
| `one.to_string()` | `String` | The key in Base32, to store and to type into the app |
| `one.address(issuer, account)` | `String` | The `otpauth://` address, to open on a phone or put in a QR code |
| `one.check(code, last)` | `Int?` | A number to store as `last` when the code is right, `none` when it is wrong or was used |
| `one.code(at = now())` | `String` | The code shown at a time, for tests |

A code is taken 30 seconds early or late, for clocks that are off, and only once: `check` refuses codes that are not newer than `last`, so store what it gives (0 at first). Turn the second step on only once the person has typed a first code. The server needs the key to check codes, so it cannot be hashed. [Seal](security.md#sealed-tokens) it if others may read the database.

`recovery_codes()` gives ten codes for signing in without the app, to show once. Store the `code_hash` of each. `use_recovery_code(code, hashes)` gives the hashes left when the code is one of them, to store in their place, and `none` when it is not.

### Signing in with two steps

After the password, answer a token of `OneUse` instead of `SignIn`. The person is not signed in until the second request, which brings the token back with a code:

```destrier
from authentication import OneUse, authenticator, new_authenticator
from authentication import code_hash, recovery_codes, use_recovery_code
from http import Request, Response
from security import hash_password, verify_password
from server import Server, Form, Limit, SignIn, SignedIn, sessions
from sql import sqlite, SqlError
from time import Duration, now

database Site on sqlite(":memory:") {
    table Person {
        email: String unique
        password: String
        key: String
        last_code: Int = 0
        recovery: String = ""
    }
}

class Refused {
    message: String

    fun status() -> Int {
        401
    }
}

fun broken(error: SqlError) -> Refused {
    Refused("try again later")
}

fun person_of(id: Int) -> Person? {
    match Person.get(Person.id == id) {
        Failure(_) => none
        person => person
    }
}

// Changes with each code used, so that a token takes one code.
fun codes_of(id: Int) -> String? {
    person = person_of(id) ?? return none
    "{person.password} {person.last_code} {person.recovery}"
}

fun second_step() -> OneUse {
    secret = "a secret of thirty-two characters!"
    OneUse("second step", secret, codes_of, expires_in = Duration.of_minutes(5))
}

app = Server(middleware = [sessions("another secret, thirty-two long!!")])

class Login {
    email: String
    password: String
}

@app.post("/login")
fun login(form: Form<Login>) -> String ! Refused {
    found = Person.filter(Person.email == form.email).first().map_failure(broken)!
    // Checked even with no such person, so that the time it takes does not say
    // who has an account.
    if !verify_password(form.password, found? { found.password }) {
        fail Refused("wrong email or password")
    }
    person = found ?? fail Refused("wrong email or password")
    second_step().token(person.id)
}

class SecondStep {
    token: String
    code: String
}

// A code has six digits: without a limit, a program could try them all.
@app.post("/login/code")
fun login_code(form: Form<SecondStep>, request: Request) -> SignIn<Int> ! Refused {
    id = match second_step().check(form.token) {
        Failure(_) => fail Refused("sign in again")
        granted => granted.account
    }
    fun same(_: Request) -> String {
        "{id}"
    }
    match Limit(5, per = Duration.of_minutes(5), name = "code", key = same).take(request) {
        Failure(_) => fail Refused("too many tries: wait a few minutes")
        _ => ()
    }
    person = person_of(id) ?? fail Refused("sign in again")
    app_codes = authenticator(person.key) ?? fail Refused("sign in again")
    step = app_codes.check(form.code, person.last_code)
    left = use_recovery_code(form.code, person.recovery.split(" "))
    changed = if !(step is none) {
        person.with(last_code = step)
    } else if !(left is none) {
        person.with(recovery = left.join(" "))
    } else {
        fail Refused("wrong code")
    }
    changed.save().map_failure(broken)!
    SignIn(id)
}

@app.get("/me")
fun me(id: SignedIn<Int>) -> String {
    "person {id}"
}

key = new_authenticator()
recovery = recovery_codes()
hashes = recovery.map(code_hash).join(" ")
Person.create("ana@example.com", hash_password("quiet river"), key.to_string(), recovery = hashes)!

fun sign_in(code: String) -> Int ! TextError {
    fun post(path: String, form: String) -> Response {
        media_type = "application/x-www-form-urlencoded"
        app.test(Request.post(path, form).with_header("content-type", media_type))
    }
    token = post("/login", "email=ana@example.com&password=quiet+river").text()!
    post("/login/code", "token={token}&code={code}").status
}

print("a code: {sign_in(key.code())!}")
print("the same again: {sign_in(key.code())!}")
print("a recovery code: {sign_in(recovery.get(0) ?? "")!}")
print("the same again: {sign_in(recovery.get(0) ?? "")!}")
print("a wrong code: {sign_in("not one")!}")
```

```text output
a code: 204
the same again: 401
a recovery code: 204
the same again: 401
a wrong code: 401
```
