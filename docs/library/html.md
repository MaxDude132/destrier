# HTML pages

The `html` module reads pages written by others: the title of a link that a visitor pasted, its picture, the data a shop puts in its scripts. (To write pages of your own, see [apps](../apps/README.md) and [the server's plain pages](server.md).)

```destrier
from html import read_html

page = read_html(
    "<title>Teapot &amp; cups</title>
    <meta content='A teapot' property=og:title>
    <p>Made of <b>china</b>,<p>in 1950",
)
print(page.title())
print(page.meta("og:title") ?? "no title")
print(page.text())
```

```text output
Teapot & cups
A teapot
Teapot & cups Made of china, in 1950
```

Reading never fails. Most pages are not valid HTML, and what can be read of them is: end tags left out or crossed, values without quotes, a page cut in the middle of a tag.

| Function | Gives | |
| --- | --- | --- |
| `read_html(text, max_size = 5000000)` | `Element` | The page. Only its first `max_size` characters are read |
| `decode_html(bytes, content_type = "")` | `String` | The text of a page's bytes, in whichever encoding it is written |
| `unescape(text)` | `String` | `&amp;` as `&`, `&eacute;` and `&#233;` as `é` |

## Elements

An `Element` has its `tag` and its `attributes` (their names in small letters), and its `children`. The page itself is an element without a tag. So is a piece of text, whose `words` hold it.

| Method | Gives | |
| --- | --- | --- |
| `attribute(name)` | `String?` | The attribute's value; `""` for one written without a value |
| `find(tag, having, of)` | `Element?` | The first element inside, at any depth, with that tag, that attribute and that value for it. Each may be left out |
| `find_all(tag, having, of)` | `List<Element>` | All of them, in the page's order |
| `text()` | `String` | What a reader sees: no scripts or styles, each run of spaces as one. Of a `script` or a `style` itself, its code |
| `title()` | `String` | The page's `<title>` |
| `meta(name)` | `String?` | The `content` of the first `<meta>` with that `property`, `name` or `itemprop` |

```destrier
from html import Element, read_html
from json import parse

class Product {
    name: String
    price: String
}

page = read_html(
    "<script type='application/ld+json'>\{\"name\": \"Teapot\", \"price\": \"42.50\"}</script>
    <ul><li><a href='/cups?size=1&amp;color=2'>Cups</a><li><a href=/plates>Plates</a></ul>",
)
data = page.find("script", having = "type", of = "application/ld+json")
product = parse<Product>(data? { data.text() } else { "" })!
print("{product.name}: {product.price}")

fun address(link: Element) -> String? {
    link.attribute("href")
}
print(page.find_all("a").map(address).present())
```

```text output
Teapot: 42.50
["/cups?size=1&color=2", "/plates"]
```

## A page from an address

A page's bytes are not always UTF-8. `decode_html` looks at the first bytes, then at the answer's `content-type`, then at the page's own `<meta charset>`. When none of them says, it reads UTF-8 if the bytes are that, and Windows-1252 otherwise. It reads UTF-8, UTF-16, Windows-1252, ISO-8859-1 and ISO-8859-15.

When the address comes from a visitor, keep the request to public servers and to a size, as shown in [HTTP requests](http.md):

```destrier network
from html import decode_html, read_html
from http import Request, send

request = Request.get("https://pypi.org/").with(public_only = true, body_limit = 3000000)
answer = send(request)!
page = read_html(decode_html(answer.body, answer.header("content-type") ?? ""))
print(page.title())
```

What a page says is a stranger's text. Widgets show it as text, never as HTML, so it is safe to show.

## Limits

- The reader does not repair a page as a browser does: text misplaced in a table stays where it is, and crossed tags such as `<b><i></b></i>` close together.
- Elements more than 180 deep are laid beside each other instead.
- Scripts are not run: what a page draws by itself is not there.
- The module runs in programs and servers, not in pages.
