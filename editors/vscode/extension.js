// Starts `mur lsp` for .mur files.
const vscode = require("vscode");
const { LanguageClient } = require("vscode-languageclient/node");

let client;

function activate(context) {
    const command = vscode.workspace.getConfiguration("murmur").get("path") || "mur";
    const server = { command, args: ["lsp"] };
    client = new LanguageClient(
        "murmur",
        "Murmur",
        { run: server, debug: server },
        { documentSelector: [{ scheme: "file", language: "murmur" }] },
    );
    client.start().catch((error) => {
        vscode.window.showErrorMessage(
            `Murmur: cannot start \`${command} lsp\` (${error.message}). ` +
                "Install the compiler or set `murmur.path`.",
        );
    });
    context.subscriptions.push({ dispose: () => client && client.stop() });
}

function deactivate() {
    return client ? client.stop() : undefined;
}

module.exports = { activate, deactivate };
