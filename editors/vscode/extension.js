// Starts `dst lsp` for .dst files.
const vscode = require("vscode");
const { LanguageClient } = require("vscode-languageclient/node");

let client;

function activate(context) {
    const command = vscode.workspace.getConfiguration("destrier").get("path") || "dst";
    const server = { command, args: ["lsp"] };
    client = new LanguageClient(
        "destrier",
        "Destrier",
        { run: server, debug: server },
        { documentSelector: [{ scheme: "file", language: "destrier" }] },
    );
    client.start().catch((error) => {
        vscode.window.showErrorMessage(
            `Destrier: cannot start \`${command} lsp\` (${error.message}). ` +
                "Install the compiler or set `destrier.path`.",
        );
    });
    context.subscriptions.push({ dispose: () => client && client.stop() });
}

function deactivate() {
    return client ? client.stop() : undefined;
}

module.exports = { activate, deactivate };
