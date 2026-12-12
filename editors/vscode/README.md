# Murmur for VS Code

Syntax colors for `.mur` files, and the Murmur language server (`mur lsp`): errors as you type, formatting (Format Document, or format on save), the type of a binding on hover, go to definition, and an outline of each file.

## Install

1. Build the compiler and put `mur` on your `PATH` (see the main README), or set `murmur.path` in your settings to the full path of `mur`.
2. Build the extension and install it:

   ```sh
   cd editors/vscode
   npm install
   npm run package                       # writes murmur-0.1.0.vsix
   code --install-extension murmur-0.1.0.vsix
   ```

To format on save, add to your settings:

```json
"[murmur]": { "editor.formatOnSave": true }
```

Module paths (`from geometry.shapes import area`) are found from the folder opened in VS Code, so open the folder that holds your entry script.
