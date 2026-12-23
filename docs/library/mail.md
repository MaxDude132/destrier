# Mail

`from mail import Mailer, Message, Mail, Preview, Attachment, Security, MailError`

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
| `site` | `String?` | none | The site's address (`"https://example.com"`): links and images of a message whose address is a path (`/account`) are there |
| `theme` | `Theme` | `Theme()` | The colors, font and sizes of the messages' [widgets](#messages-made-of-widgets), as an app's [theme](ui.md#themes) |

`Security.Tls` speaks TLS from the first byte, `Security.StartTls` connects in plain text and upgrades with STARTTLS before anything else is sent (and fails if the server does not offer it), and `Security.Plain` never encrypts: it is only for a relay on the same machine or network, and a password is never sent over it, except to this machine. With TLS, the server's certificate must be signed by an authority the system trusts and name the host.

A `Message`:

| Field | Type | Default | What it is |
| --- | --- | --- | --- |
| `sender` | `String` | | Who it is from: `"site@example.com"` or `"My site <site@example.com>"` |
| `to` | `List<String>` | | Recipients, each with an optional name like the sender |
| `subject` | `String` | | The subject; any characters, one line |
| `text` | `String?` | from `html` | The plain text body |
| `html` | `Ui<Mail>?` | none | The message as [widgets](#messages-made-of-widgets), sent as HTML; mail programs show it, and show `text` when they cannot |
| `cc`, `bcc` | `List<String>` | `[]` | Copies; `bcc` addresses get the message without being listed in it |
| `reply_to` | `String?` | none | Where answers go: for a contact form, the visitor's address |
| `headers` | `Map<String, String>` | `Map()` | Headers of your own: `Map("X-Origin" -> "contact form")` |
| `attachments` | `List<Attachment>` | `[]` | Files sent with it (see [Attachments](#attachments)) |

A message needs `text`, `html` or both. There must be at least one address in `to`, `cc` or `bcc`. Names and subjects with accents or other non-ASCII characters are encoded as mail programs expect, and bodies are sent as UTF-8. The message also gets a `Date`, a `Message-ID` and its MIME headers.

## Messages made of widgets

A message with more than plain text is written with the [widgets](ui.md) of the `ui` module, as a page is, never with HTML:

```destrier
from mail import Mailer, Message, Mail
from ui import Ui, Style, theme, column, heading, paragraph, link, divider, text

// A link that looks like a button. It takes any message type, so pages can
// use it too.
fun action<M>(label: String, to: String) -> Ui<M> {
    look = Style(
        background = theme().primary,
        color = theme().on_primary,
        underline = false,
        bold = true,
        padding_x = 20,
        padding_y = 12,
        corner = 6,
    )
    link(label, to, style = look)
}

fun welcome(name: String) -> Ui<Mail> {
    column(gap = 16, padding = 24) {
        heading("Welcome, {name}")
        paragraph("Your account is ready.")
        action("Open it", "/account")
        divider()
        text("You get this message because you signed up.", size = 12, color = theme().muted)
    }
}

mailer = Mailer("smtp.example.com", site = "https://example.com")
message = Message(
    sender = "My site <site@example.com>",
    to = ["ann@example.com"],
    subject = "Welcome",
    html = welcome("Ann <3"),
)
print(mailer.preview(message)!.text)
```

```text output
Welcome, Ann <3

Your account is ready.

Open it: https://example.com/account

----------------------------------------

You get this message because you signed up.
```

Mail programs show much less of HTML than browsers do: Outlook lays out like a word processor, and several drop style sheets. So the widgets are not written as for a page. Layouts become tables, every style is on its element, sizes are in pixels, and transparent colors are mixed with what is behind them. The message is 600 pixels wide, and narrower on a narrower screen. Text is always escaped: a name from a form cannot add markup.

**The plain text** is made from the same widgets, unless you give `text`: the address of a link after its words, an image's description, `-` before a list's items.

**Components are shared with pages.** `Mail` is the type of the messages an email's widgets send, and there are none: nothing in an email reaches the program. A component written for any message, `fun card<M>(...) -> Ui<M>`, works in a page and in an email. One that sends a page's message (`-> Ui<Msg>`) does not fit.

**A widget an email cannot show is an error when the program is checked**, where it is written, also inside of a component:

```destrier error
from mail import Mail
from ui import Ui, column, text, text_field

fun survey() -> Ui<Mail> {
    column {
        text("How was it?")
        text_field("")
    }
}
```

```text output
error: an email cannot show a `text_field`
 --> example.dst:7:9
  |
7 |         text_field("")
  |         ^^^^^^^^^^ in the widgets of an email
  = help: use a `link` to a page of the site that has it

1 error found in example.dst
```

| In an email | Widgets |
| --- | --- |
| Shown | `column`, `row`, `grid`, `table`, `list`, `spacer`, `divider`, `text`, `heading`, `paragraph`, `rich_text`, `markdown`, `image`, `link`, `progress`, `page_header`, `section` and the other parts of a page |
| Shown whole, without scrolling | `scroll`, `lazy_list` |
| Refused | `button`, the fields, `choice`, `tabs`, `menu`, `dialog`, `toast`, `stack`, `drawing`, `video`, `audio` |

Of an `on_target`, an email shows `other`. Of a style, it leaves out what only some mail programs show: shadows, outlines, animations and transitions, opacity, `hover` and the other states, `narrow`, `wide` and `short`, textures. A gradient is its first color. Outlook also draws round corners square.

**Addresses.** A link needs a whole address (`https://...`, `mailto:`, `tel:`) or a path of the `site`; an image needs one too, or `cid:name` for an inline [attachment](#attachments). Mail programs do not show `data:` images, and most do not show SVG ones. `send` fails, before anything is sent, for an address that would not work.

**To look at a message** without sending it, `mailer.preview(message)` gives what `send` would send: its `text` and its `html`. Write the HTML to a file and open it in a browser, or compare the text in a [test](../tools/testing.md):

```destrier
from files import write_file
from mail import Mailer, Message
from ui import heading

message = Message("site@example.com", ["ann@example.com"], "Hello", html = heading("Hello"))
write_file("preview.html", Mailer("smtp.example.com").preview(message)!.html ?? "")!
```

## Attachments

An `Attachment` is a file sent with the message: its name and its bytes. Its media type is the one its name says, unless it has a `kind`. An `inline` one is a picture shown by the message's widgets, by its name:

```destrier check
from mail import Mailer, Message, Attachment
from files import read_bytes
from ui import column, image, paragraph

fun invoice(number: Int, pdf: Bytes) -> Message ! FileError {
    Message(
        sender = "Shop <shop@example.com>",
        to = ["ann@example.com"],
        subject = "Your invoice",
        html = column(gap = 16) {
            image("cid:logo.png", "Our logo", width = 120)
            paragraph("Your invoice is attached.")
        },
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
