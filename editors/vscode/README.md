# Destrier for VS Code

Syntax colors for `.dst` files, and the Destrier language server (`dst lsp`): errors as you type, formatting (Format Document, or format on save), the type of a binding on hover, go to definition, and an outline of each file.

## Install

1. Build the compiler and put `dst` on your `PATH` (see the main README), or set `destrier.path` in your settings to the full path of `dst`.
2. Build the extension and install it:

   ```sh
   cd editors/vscode
   npm install
   npm run package                       # writes destrier-1.0.1.vsix
   code --install-extension destrier-1.0.1.vsix
   ```

To format on save, add to your settings:

```json
"[destrier]": { "editor.formatOnSave": true }
```

Module paths (`from geometry.shapes import area`) are found from the folder opened in VS Code, so open the folder that holds your entry script.
