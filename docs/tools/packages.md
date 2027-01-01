# Packages

A package is Destrier code shared between projects: a git repository whose version tags (`v1.2.0`) are its versions, or a folder on your machine. A project lists the packages it uses in `destrier.toml`, and imports them by name, like the library's modules.

## Using a package

```text
$ dst add github.com/someone/markdown
downloading https://github.com/someone/markdown 1.4.0
added `markdown`: github.com/someone/markdown 1.4.0
import it with `from markdown import ...`
```

`dst add` writes the package into `destrier.toml`, next to your entry script, creating the file if needed:

```toml
[package]
name = "blog"

[dependencies]
markdown = "github.com/someone/markdown@1.4.0"
```

Then any file of the project imports it:

```text
from markdown import render
from markdown.tables import Table

print(render("*Hello*"))
```

`from markdown import ...` reads the package's `lib.dst`; `from markdown.tables import ...` reads its `tables.dst`. The name is the one written in `destrier.toml`, so a package can be given another (`md = "github.com/someone/markdown@1.4.0"`, then `from md import render`). A package named like a library module (`json`) or like a file or folder at the top of the project is an error: rename one of them.

`dst run`, `dst build` and `dst check` download what is missing. Downloads are kept in `~/.cache/destrier/packages` (`~/Library/Caches/destrier/packages` on macOS), shared by every project; `DESTRIER_PACKAGES` names another folder. Downloading needs `git`. The language server never downloads: it reports a package that is not downloaded yet, and `dst check` on the program fetches it.

| Command | What it does |
| --- | --- |
| `dst add <url>` | Adds the repository at its newest version tag |
| `dst add <url>@1.2` | Adds it at `1.2.0`, or the oldest `1.x` tag after it |
| `dst add --path ../shared` | Adds a folder of your machine; it is read as it is, with no version |
| `dst add ... --name md` | Imports it as `md` instead of the name the package gives itself |
| `dst add ... --allow network,files` | Lets it use the network and files (see [What a package may do](#what-a-package-may-do)) |
| `dst remove markdown` | Removes it |
| `dst update` | Moves every package to its newest version with the same first number |
| `dst update markdown` | The same, for `markdown` only |

A URL with no scheme gets `https://`. Any URL `git clone` takes works: `git@github.com:someone/markdown`, `https://gitlab.com/someone/markdown`, a local path.

## Versions

A version in `destrier.toml` is the oldest one the project works with: `markdown = "...@1.2.0"` means `1.2.0` or a newer `1.x`. When several packages need the same one, Destrier uses the highest version any of them asks for, and never a newer one, even if it exists (Go's *minimal version selection*). So a build uses the same versions on every machine and every day, and a version moves only when someone runs `dst update` or `dst add`.

A program has one version of each package. Two packages needing different first numbers (`1.x` and `2.x`) are an error: versions with another first number are not compatible.

## The lockfile

`destrier.lock`, written next to `destrier.toml`, records the commit and a SHA-256 checksum of every package version read while choosing versions. Commit it. A download that does not match what the lockfile recorded is refused:

```text
error: https://github.com/someone/markdown 1.4.0 is not what `destrier.lock` recorded
 --> destrier.toml:5:1
  |
5 | markdown = "github.com/someone/markdown@1.4.0"
  | ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^ checksum mismatch
```

That happens when someone moved the tag to other code, or the download was changed on the way. If you trust the new code, remove its entry from `destrier.lock`.

## What a package may do

Every effect of Destrier goes through the library (printing, files, HTTP, databases, mail, the environment) or through a `foreign` block calling C. So the compiler can tell what a package is able to do, and a package may only do what the project allows it. Without `allow`, a package can only compute:

```text
error: the package `markdown` (https://github.com/someone/markdown 1.4.0) may not use the network
 --> ~/.cache/destrier/packages/github.com/someone/markdown/1.4.0/lib.dst:7:18
  |
7 | from http import get
  |                  ^^^ `get` comes from `http`
  = help: if you trust it, allow it in destrier.toml: `markdown = { ..., allow = ["network"] }`
```

```toml
[dependencies]
markdown = "github.com/someone/markdown@1.4.0"
feeds = { git = "github.com/someone/feeds", version = "0.3.1", allow = ["network"] }
```

| Effect | Lets the package use |
| --- | --- |
| `console` | `print`, `eprint`, `read_line`, the `log` module |
| `files` | the `files` module, `read_translations` of `i18n`, `Folder` of `storage`, `Upload` and `Image` of `server`, `download` of `http`, and a page's `save`, `load`, `remove` and their `_secret` forms |
| `network` | what makes requests in `http` (`get`, `send`, `stream`, `download`, `Client`, `WebSocket`...), the `network` module, `Server` and `App` of `server`, `Admin`, `Bucket`, `Pusher`, the providers of `oauth`, a page's `fetch`, `upload`, sockets, `open_url`, `script` and `inline_script` |
| `database` | `connect`, `sqlite`, `postgres` of `sql`, `redis`, and `Admin` |
| `mail` | `Mailer` and `MailSession` of `mail` |
| `environment` | `arguments`, `environment`, `exit` and the rest of the `system` module, but for running programs |
| `programs` | `run`, `run_all`, `start`, `Command` of `system`, and `install` of `updates`: another program can do anything, so allow it only to a package you trust as much as your own code |
| `device` | what a person's device has: its place, camera, microphone, notifications and clipboard, in `device`, `browser` and `sound` |
| `foreign` | [`foreign` blocks](../language/foreign.md): C code, which can do anything, so allow it only to a package you trust as much as your own code |

Whatever else a package names in the library only computes, or acts on a value that something of this table gave.

The check is on what a package's files name: a package handed a connection, a mailer or a function by your code may use it, since you gave it. A package's own packages get no more than it has: when `feeds` lets its `http_tools` use the network, `http_tools` may only do so if your project allows `feeds` the network too.

## Writing a package

A package is a folder (usually a git repository) with a `lib.dst` and any other files, and a `destrier.toml` if it has a name to suggest or packages of its own:

```text
markdown/
├── destrier.toml
├── lib.dst
└── tables.dst
```

```toml
[package]
name = "markdown"

[dependencies]
words = "github.com/someone/words@1.1.0"
```

Its files import each other from the package's folder (`from tables import Table` or `from .tables import Table`) and their own packages by the names in their `destrier.toml`. Like any imported file, they only declare things. Publish a version by pushing a tag: `git tag v1.0.0 && git push --tags`. Never move a tag once published: projects that locked it will refuse the new code.

A package that is a folder (`path = "../shared"`) is read as it is, without a lockfile entry. Only a project may use folder packages; a package downloaded from git cannot.
