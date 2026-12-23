# Mail

`from mail import Mailer, Message, Attachment, Security, MailError`

The `mail` module sends email through an SMTP server: a contact form, a sign-up confirmation, a password reset link. All of it is native, built into `dst`: the SMTP client, TLS (the bundled Mbed TLS) and the message's MIME encoding. A page in the browser cannot import it.

## Sending a message

A `Mailer` says which server to send through and how to sign in; `send` takes a `Message` and gives `Unit ! MailError`.

```destrier check
from mail import Mailer, Message
from system import environment

mailer = Mailer(
    "smtp.example.com",
    user = "site@example.com",
    password = environment("SMTP_PASSWORD") ?? "",
)
mailer.send(Message(
    sender = "My site <site@example.com>",
    to = ["me@example.com"],
    subject = "Hello",
    text = "Sent from Destrier.",
))!
```

A `Mailer`'s settings, all optional but the host:

| Setting | Type | Default | What it does |
| --- | --- | --- | --- |
| `host` | `String` | | The SMTP server's name |
| `port` | `Int?` | by `security` | 465 for `Tls`, 587 for `StartTls`, 25 for `Plain` |
| `security` | `Security` | `Security.StartTls` | How the connection is protected (below) |
| `user`, `password` | `String?` | none | Sign in with AUTH PLAIN (or LOGIN when the server offers only that) |
| `timeout` | `Duration` | 30 seconds | How long to wait for the connection and for each reply |
| `trusted_certificates` | `String?` | none | A file of certificates (PEM) to trust instead of the system's |

`Security.Tls` speaks TLS from the first byte, `Security.StartTls` connects in plain text and upgrades with STARTTLS before anything else is sent (and fails if the server does not offer it), and `Security.Plain` never encrypts: it is only for a relay on the same machine or network, and a password is never sent over it, except to this machine. With TLS, the server's certificate must be signed by an authority the system trusts and name the host.

A `Message`:

| Field | Type | Default | What it is |
| --- | --- | --- | --- |
| `sender` | `String` | | Who it is from: `"site@example.com"` or `"My site <site@example.com>"` |
| `to` | `List<String>` | | Recipients, each with an optional name like the sender |
| `subject` | `String` | | The subject; any characters, one line |
| `text` | `String` | | The plain text body |
| `html` | `String?` | none | An HTML body; mail programs show it, and show `text` when they cannot |
| `cc`, `bcc` | `List<String>` | `[]` | Copies; `bcc` addresses get the message without being listed in it |
| `reply_to` | `String?` | none | Where answers go: for a contact form, the visitor's address |
| `headers` | `Map<String, String>` | `Map()` | Headers of your own: `Map("X-Origin" -> "contact form")` |
| `attachments` | `List<Attachment>` | `[]` | Files sent with it (see [Attachments](#attachments)) |

There must be at least one address in `to`, `cc` or `bcc`. Names and subjects with accents or other non-ASCII characters are encoded as mail programs expect, and bodies are sent as UTF-8. The message also gets a `Date`, a `Message-ID` and its MIME headers.

## Attachments

An `Attachment` is a file sent with the message: its name and its bytes. Its media type is the one its name says, unless it has a `kind`. An `inline` one is a picture shown by the message's HTML, by its name:

```destrier check
from mail import Mailer, Message, Attachment
from files import read_bytes

fun invoice(number: Int, pdf: Bytes) -> Message ! FileError {
    Message(
        sender = "Shop <shop@example.com>",
        to = ["ann@example.com"],
        subject = "Your invoice",
        text = "Your invoice is attached.",
        html = "<img src=\"cid:logo.png\"> <p>Your invoice is attached.</p>",
        attachments = [
            Attachment("invoice-{number}.pdf", pdf),
            Attachment("logo.png", read_bytes("logo.png")!, inline = true),
        ],
    )
}

Mailer("smtp.example.com").send(invoice(12, read_bytes("12.pdf")!)!)!
```

Mail servers refuse messages past a size of theirs, often 10 to 25 MB; files grow by a third on the way.

## Failures

`send` fails with a `MailError`: `message` says what went wrong, and `code` is the server's reply code (550 for an unknown recipient, 535 for a refused sign-in...) when the server refused, or none when no reply explains it: no connection, a certificate that is not trusted, an address that is not one.

```destrier check
from mail import Mailer, Message, MailError

fun notify(mailer: Mailer, address: String) -> String {
    sent = mailer.send(Message(
        sender = "site@example.com",
        to = [address],
        subject = "Welcome",
        text = "Thanks for signing up.",
    ))
    match sent {
        Failure(error) => if error.code == 550 { "no such address" } else { error.message }
        _ => "sent"
    }
}

print(notify(Mailer("smtp.example.com"), "new@example.com"))
```

A line break in the subject, an address or a header is a failure too, before anything is sent: text from a form cannot add headers or recipients.

## Sessions: many messages over one connection

`send` connects, signs in, sends and says goodbye for every message. To send many, a session keeps one connection: `mailer.connect()` connects and signs in (and fails at once when it cannot), and the session's `send` sends over that connection. Open it in a [`with` block](../tutorial.md#resources-with), which ends the connection when the block ends:

```destrier check
from mail import Mailer, Message, MailError

fun announce(mailer: Mailer, addresses: List<String>) -> Unit ! MailError {
    with session = mailer.connect()! {
        for address in addresses {
            session.send(Message(
                sender = "site@example.com",
                to = [address],
                subject = "News",
                text = "We moved.",
            ))!
        }
    }
}

announce(Mailer("smtp.example.com"), ["ann@example.com", "bob@example.com"])!
```

A message the server refuses leaves the session usable for the next one. A connection the server dropped is made again once. Inside an atomic block, a session's message still goes over a connection of its own, held until the block succeeds (below).

## Order

Mail is an effect with a target of its own: sends keep the order they are written in, and run alongside everything else (prints, files, requests, databases). Two sends in a row go out one after the other; a send and a database write below it do not wait for each other.

## In atomic blocks and server handlers

A sent email cannot be taken back, so inside an [atomic block](../tutorial.md#atomic-blocks), and so in every [server handler](server.md#handlers-are-atomic), `send` does all of SMTP right away except its last step: it connects, signs in, gives the sender, the recipients and the whole message, so that a refused address or sign-in comes back as a failure there. The server delivers a message only when it gets the line that ends it, and that line is sent when the block succeeds. When the block fails, or runs again after a conflict, the connection is closed without it, and the server drops the message: a failed request sends no mail, and a request that runs twice sends it once.

```destrier check
from mail import Mailer, Message
from server import Server, Form
from system import environment

app = Server(title = "Contact")

class Contact {
    name: String
    email: String
    message: String
}

class Refused {
    message: String

    fun status() -> Int {
        502
    }
}

fun mailer() -> Mailer {
    Mailer("smtp.example.com", user = "site@example.com", password = environment("SMTP_PASSWORD") ?? "")
}

@app.post("/contact")
fun contact(form: Form<Contact>) -> String ! Refused {
    sent = mailer().send(Message(
        sender = "My site <site@example.com>",
        to = ["me@example.com"],
        reply_to = "{form.name} <{form.email}>",
        subject = "Contact from {form.name}",
        text = form.message,
    ))
    match sent {
        Failure(error) => fail Refused("the message could not be sent: {error.message}")
        _ => "thanks"
    }
}
```

The one case left: a server that refuses a message only after reading all of it (a spam filter, a size limit) refuses it after the block has succeeded, when nothing can fail any more. That refusal is printed to standard error, starting with `mail:`.
