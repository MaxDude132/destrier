# Writing these docs

This site is built with [mdBook](https://rust-lang.github.io/mdBook/) from the Markdown files in `docs/`. `book.toml` at the root of the repository configures it, and `docs/SUMMARY.md` is the table of contents: a page that is not listed there is not on the site.

## Previewing

```sh
cargo install mdbook --locked
mdbook serve --open          # rebuilds and reloads as you edit
mdbook build                 # writes the site to target/book
```

`scripts/docs-links.py` runs as an mdBook preprocessor (it needs Python 3). Links from a page to a file outside `docs/`, such as `[Dockerfile](../deploy/Dockerfile)`, would be broken on the site, so it points them at the file on GitHub; the Markdown keeps working when read on GitHub. It also gives each numbered item of the decision record an anchor (`spec-questions.md#item-58`). `theme/` holds the syntax colors for Destrier code and a few style additions.

## Examples are tests

Every fenced block whose language is `destrier` is a whole program, and `cargo test --test docs` runs it. Words after `destrier` change what is done:

| Info string | Meaning |
| --- | --- |
| `destrier` | `dst run` must succeed |
| `destrier fails` | The program compiles, then exits with a failure or a panic |
| `destrier error` | `dst check` must reject it |
| `destrier check` | `dst check` must accept it; it is not run (for servers that are only examples) |
| `destrier network` | It makes web requests; run only when `DESTRIER_DOCS_NETWORK` is set |
| `destrier file=a/b.dst` | Not a program but a file written next to the next program of the page |

A ` ```text output ` block right after a program is what it must print: standard output, or standard error with `fails` and `error`. Each program runs in a new empty folder as `example.dst`. Code that is not a whole program, such as a fragment of a declaration, goes in a ` ```text ` block, which is not run. `spec-questions.md` is not tested, since it records fragments.

```sh
cargo test --test docs                 # every page
cargo test --test docs -- rationale    # only pages whose path contains "rationale"
```

## Publishing

`.github/workflows/docs.yml` builds the site on every pull request that touches the docs, and on every push to `main` builds it and deploys it to GitHub Pages, at <https://maxdude132.github.io/destrier/>. The repository's **Settings > Pages > Build and deployment > Source** must be set to **GitHub Actions** for the deploy to work.

## Style

- Say how things work in the guide and reference pages; keep the reasons in the [design rationale](../rationale/README.md) pages and the [decision log](../decisions.md).
- Short sentences, full words, no jargon where a plain word works.
- Prefer a runnable example with its output over a description.
