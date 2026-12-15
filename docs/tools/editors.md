# Editors and the language server

`mur lsp` is a language server. Any editor that speaks the Language Server Protocol gets:

- errors as you type, in the file and in the files it imports, using the unsaved text of open files;
- formatting (the same as `mur format`);
- quick fixes for errors that come with one, such as `?` on a value that can fail (the same as `mur fix`);
- the type of a binding or expression on hover;
- go to definition: declarations in any file, local bindings and parameters, fields and methods, database tables and their columns;
- an outline of each file, including each database's tables.

It knows `database` blocks and migration files: a migration file is checked together with the file that declares its database. Module paths are found from the workspace folder the editor opened, so open the folder that holds your entry script.

## VS Code

The extension in [editors/vscode](../../editors/vscode) adds syntax colors and starts `mur lsp`. Build and install it from a clone of the repository:

```sh
cd editors/vscode
npm install
npm run package                       # writes murmur-0.1.0.vsix
code --install-extension murmur-0.1.0.vsix
```

If `mur` is not on your `PATH`, set `murmur.path` in your settings to its full path. To format on save:

```json
"[murmur]": { "editor.formatOnSave": true }
```

## Neovim

Neovim 0.11 or later, in `init.lua`:

```lua
vim.filetype.add({ extension = { mur = "murmur" } })
vim.lsp.config("murmur", { cmd = { "mur", "lsp" }, filetypes = { "murmur" }, root_markers = { ".git" } })
vim.lsp.enable("murmur")
```

## Helix

In `languages.toml`:

```toml
[[language]]
name = "murmur"
scope = "source.murmur"
file-types = ["mur"]
roots = [".git"]
comment-token = "//"
indent = { tab-width = 4, unit = "    " }
language-servers = ["murmur"]
auto-format = true

[language-server.murmur]
command = "mur"
args = ["lsp"]
```

## Other editors

Any LSP client works: run `mur lsp`, which talks over standard input and output. Zed adds languages only through extensions, so it needs a small Zed extension that is not written yet.

Not offered yet: completion, rename and find references.
