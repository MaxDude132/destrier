# Destrier for VS Code

Syntax colors for `.dst` files, the Destrier language server (`dst lsp`): errors as you type, formatting (Format Document, or format on save), the type of a binding on hover, go to definition, and an outline of each file; and the debugger (`dst debug`).

## Install

1. Build the compiler and put `dst` on your `PATH` (see the main README), or set `destrier.path` in your settings to the full path of `dst`.
2. Build the extension and install it:

   ```sh
   cd editors/vscode
   npm install
   npm run package                       # writes destrier-1.4.0.vsix
   code --install-extension destrier-1.4.0.vsix
   ```

To format on save, add to your settings:

```json
"[destrier]": { "editor.formatOnSave": true }
```

Module paths (`from geometry.shapes import area`) are found from the folder opened in VS Code, so open the folder that holds your entry script.

## Debugging

Open a `.dst` file, set breakpoints in the gutter and press F5 (Run and Debug, then "Destrier"). VS Code writes a `launch.json` like:

```json
{
  "type": "destrier",
  "request": "launch",
  "name": "Debug the current file",
  "program": "${file}",
  "cwd": "${workspaceFolder}",
  "args": [],
  "stopOnEntry": false
}
```

Continue, step over, step into, step out and pause work as usual; the Variables panel shows the bindings in scope, as `print` shows them. See [the debugger](../../docs/tools/debugging.md) for how it works.
