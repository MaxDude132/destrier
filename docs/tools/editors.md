# Editors and the language server

`dst lsp` is a language server. Any editor that speaks the Language Server Protocol gets:

- errors as you type, in the file and in the files it imports, using the unsaved text of open files;
- formatting (the same as `dst format`);
- quick fixes for errors that come with one, such as `?` on a value that can fail (the same as `dst fix`);
- the type of a binding or expression on hover;
- go to definition: declarations in any file, local bindings and parameters, fields and methods, named arguments, database tables and their columns, and the names of an import;
- completion: the fields and methods of a value after `.` (also built-in types such as `String` and `List`), a table's columns and functions after `User.`, a row's columns, an enum's variants after `Shape.`, the names in scope (nearest binding first, with its type), the file's declarations and imports, keywords, the modules and names of an import, and in a database the tables a `table` line can list;
- find references and rename, across every file of the workspace, including files the current one does not import;
- an outline of each file, including each database's tables.

It knows `database` blocks and migration files: a migration file is checked together with the file that declares its database. Module paths are found from the workspace folder the editor opened, so open the folder that holds your entry script.

## VS Code

The extension in [editors/vscode](../../editors/vscode) adds syntax colors, starts `dst lsp`, and runs programs under the debugger (`dst debug`, see [Debugging and coverage](debugging.md)): set breakpoints in the gutter and press F5. Build and install it from a clone of the repository:

```sh
cd editors/vscode
npm install
npm run package                       # writes destrier-1.2.0.vsix
code --install-extension destrier-1.2.0.vsix
```

If `dst` is not on your `PATH`, set `destrier.path` in your settings to its full path. To format on save:

```json
"[destrier]": { "editor.formatOnSave": true }
```

## Neovim

Neovim 0.11 or later, in `init.lua`:

```lua
vim.filetype.add({ extension = { dst = "destrier" } })
vim.lsp.config("destrier", { cmd = { "dst", "lsp" }, filetypes = { "destrier" }, root_markers = { ".git" } })
vim.lsp.enable("destrier")
```

## Helix

In `languages.toml`:

```toml
[[language]]
name = "destrier"
scope = "source.destrier"
file-types = ["dst"]
roots = [".git"]
comment-token = "//"
indent = { tab-width = 4, unit = "    " }
language-servers = ["destrier"]
auto-format = true

[language-server.destrier]
command = "dst"
args = ["lsp"]
```

## Other editors

Any LSP client works: run `dst lsp`, which talks over standard input and output. Zed adds languages only through extensions, so it needs a small Zed extension that is not written yet.

## Rename and find references

Find references lists every place a name stands for the same declaration: the declaration, its uses, the imports that name it, named arguments (`Circle(radius = 2.0)` is a use of the field `radius`), the field of a pattern (`Shape.Circle { radius }`), and for a reference column `user` its `user_id` too. Two things with the same name are kept apart: a local `name` is not a field `name`. The language server checks each file of the workspace that contains the name, so it finds uses in files the current one does not import, such as a second script.

Rename changes the same places, with a few rules:

- An `as` name (`from shapes import area as surface`) renames only itself, in its file; renaming `area` leaves `surface` in place.
- In a shorthand pattern, the other name is kept: renaming the field `radius` writes `Shape.Circle { size: radius }`, renaming the local writes `Shape.Circle { radius: r }`.
- Renaming `Shape` changes `Shape.Circle`, renaming `Circle` changes it too.
- Built-in and library names cannot be renamed, and a new name that is a keyword is refused.
- If a file that contains the name has errors, rename refuses (fix them first): a file that does not load cannot be searched, and a use it holds would be missed.
- Migration files are left alone: their `data` blocks use the tables as they were then. After renaming a column or a table, run `dst migrations make`, which asks whether it was renamed and writes the migration.
- SQL written as text (a `view`, a `trigger`, `Shop.query("...")`) is not changed: change it by hand.
