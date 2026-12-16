# Editors and the language server

`dst lsp` is a language server. Any editor that speaks the Language Server Protocol gets:

- errors as you type, in the file and in the files it imports, using the unsaved text of open files;
- formatting (the same as `dst format`);
- quick fixes for errors that come with one, such as `?` on a value that can fail (the same as `dst fix`);
- the type of a binding or expression on hover;
- go to definition: declarations in any file, local bindings and parameters, fields and methods, database tables and their columns;
- an outline of each file, including each database's tables.

It knows `database` blocks and migration files: a migration file is checked together with the file that declares its database. Module paths are found from the workspace folder the editor opened, so open the folder that holds your entry script.

## VS Code

The extension in [editors/vscode](../../editors/vscode) adds syntax colors, starts `dst lsp`, and runs programs under the debugger (`dst debug`, see [Debugging and coverage](debugging.md)): set breakpoints in the gutter and press F5. Build and install it from a clone of the repository:

```sh
cd editors/vscode
npm install
npm run package                       # writes destrier-1.0.1.vsix
code --install-extension destrier-1.0.1.vsix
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

Not offered yet: completion, rename and find references.
