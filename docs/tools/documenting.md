# Documenting a project

`dst docs` writes the documentation of a project as a folder of web pages, from its public declarations and the comments right above them:

```destrier check
// Prices, and what they add up to.

// A price in whole cents, so that sums are exact.
class Price {
    // Never negative.
    cents: Int

    // This price `count` times.
    fun times(count: Int) -> Price {
        Price(self.cents * count)
    }
}
```

```sh
dst docs                    # the .dst files below the current folder, in docs-html/
dst docs --output site shop # those below shop/, in site/
```

- `index.html` lists the modules, each with the first sentence of its declarations' comments, and searches them. Each module has a page, `shop.prices.html`, with the declarations as written, without bodies. The types of the project are links.
- The comment at the top of a file, with a blank line after it, is about the module.
- A comment is written as plain text; `` `code` `` in it is shown as code, and a blank `//` line starts a new paragraph. Lines starting with `- ` are a list, and lines indented by four spaces are code.
- What is `private`, tests and benchmarks are left out, and so are top-level statements.

The pages need no other file, follow the reader's light or dark theme, and can be served from any web host.
